//! **F18a (MYHSN-76, D-35):** modul Financie — knihy, nastavenia, členstvo.
//!
//! Tri vety, ktoré držia celý rez:
//!
//! 1. **Zápis je operácia, nie UPDATE.** Všetko sa píše ako `fin.op`
//!    (kind 15) do **ledger** kanála (1 kniha = 1 kanál). Projekcia
//!    (`fin_*` tabuľky) je **čistá funkcia logu**: aplikuje sa v tej
//!    istej transakcii ako append (D-35 — log a projekcia nikdy
//!    nerozídu) a dá sa **rebuildnúť** prečítaním logu od nuly.
//! 2. **Pravidlá pozná modul.** `validate_op` (štruktúra),
//!    [`pre_append_check`] (stav: členstvo, role, verzie, škály) a
//!    [`apply_op`] (projekcia) bývajú **pred** `alloc_seq` (D-37) —
//!    odmietnutie nenechá dieru v poradí kanála.
//! 3. **Kniha je súkromná.** Ledger kanál nevznikne cez `POST /channels`,
//!    nie je v `GET /channels` ani v epochách WS, jeho záznamy sa
//!    neposúvajú pushom a diagnostické read-cesty (`GET /records/{hash}`,
//!    `GET /channels/{id}/records`) ich nevydajú. Člen číta projekciu cez
//!    `/m/finance/*`; channel id (32b náhoda) je capability — kto ho
//!    nepozná, knihu ani nedostiahne.
//!
//! # Rozhodnutia tohto rezu (podrobné odôvodnenie v MR)
//!
//! - `fin_member.public_key_hex` drží **hex account id** — identita v
//!   MyHood je účet (32b), device kľúče sa naň mapujú (`device_keys`);
//!   členstvo teda prežije pridanie/revokáciu zariadenia.
//! - `fin_book.currency_scale` je oproti zadaniu navyše: D-35 viaže
//!   „najmenšia jednotka ISO 4217, vlastné meny max 8 desatinných“ —
//!   škálu potrebujeme per-kniha, inak `currency_scale` Reject nemá čo
//!   kontrolovať.
//! - `expected_version` je **optimistic locking** na úrovni operácie:
//!   klient pošle verziu, ktorú videl; uzol ju porovná s `fin_book.version`
//!   pred alokáciou (409/`expected_version`). Zmysel to dá v kombinácii s
//!   `op_id` (UUID): **zlyhanie je rozlíšiteľné od úspechu** — dvakrát
//!   odoslaná rovnaká operácia (rôzne razítka, ten istý `op_id`) sa
//!   aplikuje raz (`fin_applied_op` no-op) a druhý pokus sa **nepovažuje**
//!   za conflict, lebo `op_id` bol aplikovaný už skôr.
//!   **WI 162 rez 2:** verziu čítame z obálky **aj** z `data` (kľúč je
//!   povolený v `data` od WI 149, aby WS klient nedostal `unknown_field`).
//!   Je-li v oboch a líšia sa, operácia padá na 422
//!   `expected_version_conflict` — tichá precedencia jednej strany by bola
//!   tou istou lživosťou, len obrátene (D-64).
//! - roly: **päť rolí podľa doc 1018 §4** — `owner` (Vlastník), `manager`
//!   (Správca), `accountant` (Účtovník), `member` (Člen), `reader`
//!   (Čitateľ). Pôvodný rez mal tri kódy (`owner`/`editor`/`viewer`);
//!   migrácia **v2** zlúči 3→5 bez straty informácie: `editor → member`,
//!   `viewer → reader` (TEXT na TEXT, čitateľné späť — žiadne číselné
//!   mapovanie). `apply_op` normalizuje aliasy aj pri rebuildu starého
//!   logu (projekcia zostáva čistou funkciou logu), preto je
//!   `FIN_PROJECTION_VERSION` 2. Práva tohto rezu (matica §4, riadok
//!   "rozhodnutia"): nastavenia knihy a členstvo **owner + manager**
//!   (manager nesiahne na ownera — stĺpec "členovia: áno (nie vlastníka)"),
//!   prevod vlastníctva **len owner**, čítanie (kniha/nastavenia/členovia)
//!   **akákoľvek rola**. Zakladať knihu môže hociktorý aktívny účet
//!   (matika vládne vnútri knihy, nie právu vlastniť knihu — zakladateľ
//!   sa stáva ownerom). Per-účet povolenia `member`/`reader` a stĺpce
//!   transakcie/účty/export/mazanie **neriešime** — účty sú ďalší rez (TODO).
//! - kategórie: šablóny `family`/`business` prinesú preddefinované
//!   kategórie do `fin_category` už teraz (čisté: kategórie sú dáta v
//!   `op`, projekcia je potom čistá funkcia); CRUD kategórií a účty
//!   prídu až s ich rezom. Názvy v jazyku knihy (`lang`: sk/en/de).

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use myhsn_core::channel::{Channel, ChannelKind};
use myhsn_core::modules::{
    LimitSpec, Module, ModuleId, ModuleLimits, ModuleMigration, ModuleName, ModuleOpError,
    RestRight, RestRightSpec,
};
use myhsn_core::record::{from_hex, to_hex, Envelope, Payload, RecordHash, RecordKind};

use crate::api::{
    bearer_token, lock, now_secs, session_account, ApiError, MSG_ACCOUNT_NOT_FOUND,
};
use crate::store::{Store, StoreError};

use super::ModuleRouterState;

/// **WI 316 (D-127):** jediná rodina interných prefixov klientskej chybovej
/// obálky a jedno ich orezávanie (`client_detail`). Používajú ju obe
/// importové cesty (commit aj undo) aj `reject()`, aby sa to isté pravidlo
/// neudržiavalo v troch kópiách (D-37); stráž je jeden test
/// `tests/finance_wi316_error_envelope_guard.rs`.
pub mod error_envelope;

/// Perzistencia účtov a transakcií (F18c, MYHSN-78). DCÉRSKY modul — vidí
/// súkromné funkcie tohto modulu (`is_uuid`, `check_amount_scale`,
/// `member_role`, `sql_err`), preto sa tu nič nekopíruje (D-37).
pub mod accounts;

/// Vlastné polia entít (F18f, MYHSN-81). Tiež dcérsky modul: používa
/// tú istú maticu rolí, tú istú bránu a ten istý kontrolný súčet (D-37).
pub mod fields;

/// Príjemcovia (F18e rez 1, MYHSN-80 / WI 124). Tiež dcérsky modul: používa
/// tú istú maticu rolí, tú istú bránu a ten istý kontrolný súčet (D-37).
pub mod payees;
pub mod payee_rules;

/// REST cesty vlastných polí (F18f rez 1). Tiež dcérsky modul: používa tú
/// istú validáciu, tú istú bránu a tú istú maticu rolí ako WS (D-37).
pub mod rest_fields;

/// REST cesty pre účty a transakcie (F18c rez B). Tiež dcérsky modul:
/// používa tú istú validáciu, tú istú bránu a tú istú maticu rolí ako WS.
pub mod rest_accounts;
pub mod rest_tags;
/// REST cesty príjemcov (F18e rez 1, WI 124). Tiež dcérsky modul: používa tú
/// istú validáciu, tú istú bránu a tú istú maticu rolí ako WS (D-37).
pub mod rest_payees;
pub mod rest_payee_rules;
/// Vnorené kategórie (F18e rez 1, **WI 56**): strom v projekcii s
/// materializovanou cestou (migrácia V11), agregácia bez rekurzívneho
/// dotazu. Tiež dcérsky modul — rovnaká validácia, brána, matica rolí.
pub mod categories;
pub mod rest_categories;
/// Prílohy transakcií (F18g rez 1, MYHSN-82 / WI 58): **ďalšia trieda
/// existujúcej media vrstvy** (blob = `media` trieda 3), väzba na transakciu
/// a kvóta **per kniha** v projekcii `fin_attachment` (migrácia V12,
/// D-100: merge až po OK druhého manažéra). Tiež dcérsky modul — rovnaká
/// validácia, brána, matica rolí (D-37).
pub mod attachments;
/// REST cesty príloh (F18g rez 1, WI 58). Aditívne: žiadna existujúca
/// route/pole sa nemení; binárny obsah naďalej slúži media vrstva.
pub mod rest_attachments;
pub mod splits;
/// **WI 264 (F20.2-1):** doména schvaľovania výdavkov — doménové typy a
/// čisté funkcie pravidiel (limit → počet schvaľovateľov, zákaz self-approve,
/// prechody stavov, derivovaný status). **WI 267 (F20.2 rez 2)** k tomu
/// pridáva write-cestu: `fin_expense` + append-only `fin_expense_approval`
/// + per-knihná politika v `fin_setting`, migráciu `expenses::MIGRATION_V19`
/// (D-153: V19 viazaná na túto kartu, slot 19 po merge `130!174`) a operácie
/// `expense_create`/`expense_update`/`expense_approve`. Tiež dcérsky modul —
/// rovnaká validácia tvaru, brána aj matica rolí (D-37).
pub mod expenses;
/// **WI 532 (D-100, rozhodnutie #6414 — návrh A):** bločky k výdavkom —
/// nová STRICT tabuľka `fin_expense_attachment` (migrácia V27), opy
/// `expense_attachment_add`/`expense_attachment_remove`, zdieľaná kvóta
/// per kniha s prílohami transakcií (`attachments::book_bytes_used`),
/// trash namiesto hard delete (D-36). Rovnaká validácia tvaru, brána aj
/// aplikácia (D-37).
pub mod expense_attachments;
/// **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy z
/// MMEX — nová STRICT tabuľka `fin_book_rate_history` (migrácia V30), op
/// `book_rate_upsert` (63. typ, aditívne na konci `OP_TYPES`), zápis
/// **iba cez ops** (#6783 bod 1: undo/backup stoja na replay logu), feed
/// súčtu + `FIN_PROJECTION_VERSION` 20 → 21 (#6783 bod 2: kurzy sú obsah
/// knihy). Rovnaký vzor ako `expense_attachments` (D-37).
pub mod book_rates;
/// **WI 263 (F19e-3):** väzba nôh prevodu — migrácia V16 `fin_transfer_link`
/// (tabuľa nôh podľa M2 #3243) + dva riadky na pár v aplikácii `txn_create`.
pub mod transfer_link;
pub mod tags;
/// **WI 250 (F19d):** import MMEX → knihy. Dry-run + zápis cez existujúcu
/// write-cestu (`fin.op` v ledger kanáli + projekcia v tej istej SQLite
/// transakcii), idempotencia cez deterministické `op_id` + `fin_applied_op`
/// (D-35), rollback celej transakcie. **Žiadna migrácia, žiadna nová
/// tabuľka, žiadna nová REST ruta** (D-100 — návrh migrácie je len v MR).
pub mod mmex_import;
/// Plánované transakcie (F18h rez 2, **WI 59**): plán je `fin.op` v
/// existujúcom logu operácií — **žiadna nová tabuľka, žiadna migrácia**.
/// Tvar validuje `plans::validate_shape`, stav a rola riadok v `gate_op`;
/// generovanie termínu ide **rovnakou write-cestou** ako manuálna
/// transakcia (`rest_accounts::submit_core`).
pub mod plans;
/// Rozpočty (F18j rez 2, **WI 61**): rozpočet je `fin.op` v existujúcom
/// logu operácií — **žiadna nová tabuľka, žiadna migrácia V15** (D-100).
/// Tvar validuje `budgets::validate_shape`, stav a rola riadok v `gate_op`
/// (kategória, mena a mierka voči knihe); projekcia je vedomé no-op po
/// precedentu `plans` — skutočnosť počíta doména rez 1 z `fin_transaction`.
pub mod budgets;
/// Čítacia REST cesta rozpočtov (F18j **rez 3**, **WI 61**): sken logu
/// `fin:<book_id>` (`budgets::current_budgets`), row-value keyset quadrupliou
/// `(year, month, category_id, budget_id)`, strop stránky. **Aditívne** —
/// žiadna existujúca route sa nemení, žiadna migrácia, žiadny nový op typ.
pub mod rest_budgets;
/// REST čítacia cesta dashboardu (F18m **rez 1**, WI 64): agregácie len z
/// projekcií `fin_*` — žiadny sken logu (karta to výslovne zakazuje v
/// meranej ceste), rozpočty preto v reze 1 chýbajú.
pub mod rest_dashboard;
/// REST vrstva **report buildera** (F18o **WI 66**, MYHSN-90): dotaz sa
/// zostavuje z uzavretých stavebných blokov (žiadne užívateľské SQL ani
/// Lua, MF-6) a mieri rovnakú bránu výkonu ako report WI 65 — zdieľa
/// rozmerovú tabuľku `report_dim` aj predikáty `txn_filter_sql`.
pub mod rest_report_builder;
/// REST čítacia cesta plánov a spúšť scheduleru (F18h rez 3, **WI 59**):
/// sken logu s row-value keyset stránkovaním + `POST …/plans/run`
/// (idempotentný scheduler, žiadny časovač v procese).
pub mod rest_plans;
/// REST vstupeň upomienok (F20.7 G2b, **WI 344**): `POST …/reminders/run`
/// (beh pre referenčný deň, `RunReport`) a `GET …/reminders` (FE schránka).
/// Výpočet je `reminders` (WI 274), tabuľa je `reminder_log` (WI 338) —
/// tento modul len prekladá ich výsledok na HTTP (D-37).
pub mod rest_reminders;

/// Meny a kurzy (F18b rez 2, **WI 136**): register ISO 4217 perzistovaný
/// v `fin_currency`, historické kurzy v `fin_rate_history` (kanonický
/// TEXT, D-35), migrácia V9 a REST cesty `currencies`/`rates`. Tiež
/// dcérsky modul — `caller`, `db_err`, `lock` z tohto modulu (D-37).
pub mod currencies;

/// Faktúry — vydané a prijaté (F20.1, **WI 262**): entita s číslom
/// (unikátnym v knihe bez ohľadu na veľkosť písmen), dátumom, splatnosťou,
/// odkazom na príjemcu a položkami; migrácia V16 (**dočasné číslo**, D-62),
/// operácie `invoice_create`/`invoice_update`. Tiež dcérsky modul —
/// rovnaká validácia tvaru, brána, matica rolí aj súčet (D-37).
pub mod invoices;
/// REST cesty faktúr (F20.1 rez 1, **WI 262**): výpis/detail + zápis cez
/// tú istú write-cestu ako WS (`submit` → `fin.op`). **Aditívne** —
/// žiadna existujúca ruta sa nemení.
pub mod rest_invoices;
/// **WI 530:** aging faktúr — `GET …/invoices/aging`, prehľad otvorených
/// pohľadávok a záväzkov v košoch omeškania od `due_date`. Čisté čítanie
/// projekcie: zostatok z `fin_payment_link` tou istou cestou ako export
/// WI 282 (D-37), referenčný deň z parametru (doména nevidí hodiny),
/// žiadny `fin.op`, žiadna migrácia, žiadný bump verzií.
pub mod rest_invoice_aging;
/// Projekty a nákladové strediská (F20.3, **WI 265**): entita s druhom
/// (`project`/`cost_center`), menom (unikátnym v knihe a druhu bez ohľadu
/// na veľkosť písmen, kôš ho uvoľňuje) a poznámkou; migrácia V18,
/// operácie `project_create`/`project_update` a aditívne väzbové pole
/// `project_id` na transakciách. Tiež dcérsky modul — rovnaká validácia
/// tvaru, brána, matica rolí (D-37).
pub mod projects;
/// REST cesty projektov (F20.3, **WI 265**): výpis/detail (+ agregát
/// viazaných transakcií) + zápis cez tú istú write-cestu ako WS
/// (`submit` → `fin.op`). **Aditívne** — žiadna existujúca ruta sa nemení.
pub mod rest_projects;
/// REST cesty vydavkov (F20.2 rez 2, **WI 267**): výpis/detail + zápis cez
/// tú istú write-cestu ako WS (`submit` → `fin.op`). **Aditívne** —
/// žiadna existujúca ruta sa nemení.
pub mod rest_expenses;
pub mod rest_payment_link;
pub mod payment_pairing;
/// Upomienky faktúr (F20.6, **WI 274**): nastavenie v `fin_setting`,
/// detekcia po lehote nad prah a text upomienky. **Aditívne** — žiadna
/// migrácia, žiadny bump verzií, žiadna nová `OP_TYPES` položka;
/// odosielanie nie je zapojené (uzol nemá notifikačný systém, viď
/// hlavička modulu).
pub mod reminders;
/// **WI 338 (F20.7 G2a, D-178):** **stav** upomienok — append-only
/// `fin_reminder_log` (migrácia V21) a doménová funkcia „vyhodnoť a zapíš"
/// s referenčným dňom ako parametrom. **mimo logu operácií:** žiadna nová
/// položka `OP_TYPES`, žiadny `apply_op`, žiadny feed súčtu a preto **žiadny
/// bump `FIN_PROJECTION_VERSION`** (písomné OK M2 #4201, podmienka 5).
/// Od [`reminders`] sa líši presne jedným: ten výpočet mal, tento ho ukladá.
pub mod reminder_log;
/// **WI 536 (D-100 OK #6507, možnosť B):** notifikácie schvaľovania —
/// append-only `fin_expense_reminder_log` (migrácia **V28**) a beh
/// „vyhodnoť čakajúce výdavky a zapíš upomienku". Rovnaký vzor ako
/// [`reminder_log`] (INSERT OR IGNORE + PK per deň, `generated_on`, mimo
/// op-logu), iný predmet upomínania: **čakajúci výdavok** nad prahom
/// `expense_approval.required_over`. Gate je tá istá strictly-greater
/// podmienka ako vo [`expenses::required_approvers_for`] — žiadne druhé
/// pravidlo (D-37). **Aditívne:** `fin_reminder_log` zostáva bez zmeny,
/// `OP_TYPES` ostáva na 62 (žiadne nové op), feed súčtu sa nemení →
/// `FIN_PROJECTION_VERSION` ostáva 20.
pub mod expense_reminder_log;
/// REST vstupeň upomienok schvaľovania (**WI 536**): `POST
/// …/expense-reminders/run` — beh pre referenčný deň s `RunReport` rovnakého
/// tvaru ako fakturačný `…/reminders/run`. Doména je [`expense_reminder_log`],
/// tento modul len prekladá jej výsledok na HTTP (D-37).
pub mod rest_expense_reminders;
/// **WI 278 (F20.2/F20.6):** write-cesta nastavenia knihy do `fin_setting` —
/// operácia `book_setting_set` píše jeden zo **štyroch** kľúčov, ktoré modul
/// už číta (prah a počet schvaľovateľov politiky výdavkov, prah a opakovanie
/// upomienok). **Aditívne** — žiadna migrácia, žiadny bump `FIN_SCHEMA_VERSION`
/// ani `FIN_PROJECTION_VERSION`, žiadna nová tabuľka: tabuľku vytvorila
/// `expenses::MIGRATION_V19` a až doteraz do nej nikto nepísal. Validácia
/// volá **ten istý parser** ako čítanie (`expenses::parse_policy_value`,
/// `reminders::parse_days_value`) — druhá kópia rozsahu je zakázaná (D-37).
/// Právo je existujúci riadok matice `settings_update`, nie druhé právo.
/// `fin_setting` zostáva **mimo feedu súčtu** (D-35/D-59 — konfigurácia nie je
/// obsah); rebuild ju **maže** a replay ju obnovuje z logu (WI 372, #5799).
pub mod book_setting;
/// REST cesta nastavenia knihy (**WI 278**): `GET|PUT
/// /m/finance/books/{b}/book-settings` — čítanie tými istými parsermi,
/// zápis tou istou write-cestou ako WS (`submit` → `fin.op`). **Aditívne** —
/// existujúca ruta `…/settings` (8 stĺpcov `fin_book`) sa nemení.
pub mod rest_book_setting;
/// **WI 277 (F20-T, doc 1127 §6):** šablóny kníh ako **sled existujúcich
/// operácií**. Šablóna „Firma“ = strom kategórií (`Dohadné účty` →
/// `DPH základne`, `DPH sadzby`) a predvolený projekt `Firma`, vyjadrený
/// operáciami `category_create` (WI 56) a `project_create` (WI 265).
/// **Čisté dáta:** modul neotvára SQL spojenie, nemá migráciu, nepridáva
/// položku do `OP_TYPES` ani bulk-op, a `TEMPLATES` pri `book_create`
/// (`empty|family|business`) nemení. Idempotencia je v deterministickom
/// id (precedent `payment_pairing::link_id`), nikdy v mene — duplicitné
/// mená kategórií sú legálne (rozhodnutie riaditeľa #1788).
pub mod book_template;
/// **WI 349 (F18k rez 1):** majetok — tabuľa `fin_asset` (migrácia V22) a
/// operácie `asset_create` / `asset_update` / `asset_trash`. Doména
/// (`crates/finance/src/asset.rs`) sa **neprepisuje**, len uskladňuje.
/// `trashed_at` (kôš, #4581) je **oddelený** od `closed_at` (uzavretý majetok,
/// WI 92). **REST routy, fixtúry a dashboard v tomto MR nie sú** — druhé MR.
pub mod assets;
/// **WI 349 (F18k rez 2A):** REST dvere nad asset doménou — handler,
/// ktorý **len pridáva dvere**: tvar rieši `assets::validate_shape`, stav
/// a rolu `assets::gate` (D-37, jedna validácia pre WS aj REST). Žiadne
/// nové pravidlá; fixtúry, dashboard a migrácie v tomto MR nie sú.
pub mod rest_assets;
/// **WI 350 (F18l MR b, čítanie):** REST dvere nad investičnými tabuľami —
/// štyri **GET** cesty (zoznam akcií, detail s polohou, história cien,
/// obchody). Write dvere tento rez nedelá; čítanie stráži `require_member`
/// (404 `book_not_found`), akcia mimo knihy je 404 `stock_not_found`
/// (D-127), peniaze a kusy idú reťazcom (D-35/D-68).
pub mod rest_stocks;

/// **WI 350 (F18l rez 1, krok 1):** investície — tabule `fin_stock`,
/// `fin_trade`, `fin_price` (migrácia V23, OK riaditeľa #4840 variant A:
/// LOT ako stĺpec nákupu s parciálnym unikátnym indexom, žiadna tabuľa
/// `fin_lot`). Krok 1 je **len schéma + feede**; `OP_TYPES`, `gate_op`,
/// `pre_append_check`, `validate_shape` a `apply_op` doplní druhý rez karty.
pub mod investments;

/// **WI 351:** uložené filtre transakcií — tabuľa `fin_saved_filter`
/// (migrácia V25, písomné OK riaditeľa) **mimo logu operácií**: žiadny
/// op, žiadny feed, `FIN_PROJECTION_VERSION` nerastie (18 ostáva, D-35).
/// Kritériá validuje **ten istý parser** ako `transactions/report`
/// (D-37); stropy 50 / 4 KiB majú menovité kódy (D-127).
pub mod saved_filters;
/// REST dvere WI 351: `GET|POST /m/finance/books/{b}/saved-filters` a
/// `DELETE …/saved-filters/{filter_id}`. **Aditívne** — žiadna
/// existujúca ruta sa nemení.
pub mod rest_saved_filters;
/// **WI 372 (časť a):** daňové údaje strán (IČO, DIČ, IČ DPH, IBAN) —
/// jediný doménový modul, ktorý ich **validuje**, a domov migrácie
/// `MIGRATION_V26`. Pravidlo tu vlastní doména, nie volajúci (D-37):
/// `payees`, `book_setting` aj `invoices` do neho siahnu, nikde inde sa
/// tvar IČO/IBAN nerozhoduje.
pub mod tax_data;

/// Id modulu — kľúč konfigurácie, auditu aj cesty `/m/finance/…`.
pub const FIN_ID: ModuleId = "finance";

/// Verzia **schémy** modulu (tabuľky `fin_*`), očakávaná touto binárkou.
/// v2 = zlúčenie rolí 3→5 podľa doc 1018 §4 (migrácia hodnôt `fin_member.role`).
/// v3 = účty a transakcie (F18c rez A), v4 = cache kontrolného súčtu (D-59),
/// v5 = štítky (F18e rez 3), v6 = riadky rozdelenia (F18d rez 1, MYHSN-79),
/// v7 = vlastné polia entít (F18f, MYHSN-81), v8 = aditívne stĺpce účtu
/// (F18c, WI 54), v9 = príjemcovia (F18e rez 1, WI 124).
///
/// Toto číslo **musí ísť ruka v ruke s najvyššou migráciou**:
/// `apply_module_migrations` filtruje `m.version > stored && m.version <=
/// binary_version`, takže migrácia s vyšším číslom, než je deklarácia, sa
/// **ticho nepoužije** — žiadna chyba, len chýbajúce tabuľky. Práve preto sa
/// poradie verzií musí rovnať poradiu zlúčení.
/// Strop laddera migrácií = `binary_version`. **Sedmička (F18f, MYHSN-81):**
/// V6 patrila F18d splitom (D-72) a V7 vlastným poliam. Test
/// `d62_finance_ladder_matches_schema_version` trvá na tom, že čísla
/// migrácií sú presne `1..=FIN_SCHEMA_VERSION` — medzera v ladderi nie je
/// len štylistika, `apply_module_migrations` by pri nej vyššiu migráciu
/// odmietol (`AboveBinary`) alebo nižšiu ticho preskočil (D-62).
/// **Osmička (F18c, MYHSN-78):** aditívne stĺpce účtu, ktoré karta vyžaduje a
/// uzol ich nikdy neuchovával — `favorite`, `icon`, `account_number`,
/// `initial_date`. Rezervované na WI 54 (pozn. 1001) **pred prvým commitom**,
/// lebo poradie verzií sa musí rovnať poradiu zlúčení.
/// **Deväťka (F18b rez 2, WI 136):** perzistencia mien a kurzov — tabuľky
/// `fin_currency` (seed ISO registra) a `fin_rate_history` (kurzy ako
/// kanonický TEXT). Rezervované na WI 136 **pred prvým commitom** z
/// rovnakého dôvodu (D-62): keby si deväťku nárokoval iný rez a WI 136 by
/// prišiel skôr, ladder by sa rozšiel s poradiem merge a
/// `apply_module_migrations` by migráciu ticho preskočil.
/// **Desiatka (F18e rez 1, WI 124):** tabuľka `fin_payee`. Táto karta si
/// pôvodne nárokovala deväťku; WI 136 ju mal rezervovanú a zlúčil sa skôr,
/// a keď D-62 viaže číslo na **poradie merge**, payee patrí na desiatku.
/// Nárokovať si dve migrácie pod jedným číslom by ladder rozbilo —
/// `apply_module_migrations` filtruje `version > stored && version <=
/// binary_version`, takže duplikát by druhú migráciu ticho prehltol.
/// **Jedenásťka (F18e rez 1, WI 56):** stĺpce stromu kategórií
/// (`parent_id`, `path`, `depth`) + index ciest v existujúcej
/// `fin_category`. Aditívna — žiadny publikovaný formát sa nemení,
/// existujúce kategórie dostanú cestu samého seba. Rezervované na WI 56
/// **pred prvým commitom** (D-62: poradie verzií = poradie merge).
/// **Dvanásťka (F18g rez 1, WI 58):** tabuľka `fin_attachment` — väzba
/// prílohy na transakciu + kvóta per kniha. Aditívna: len nová tabuľka
/// a indexy; `media` (media vrstva) sa ALTERom nesahá — príloha je
/// **trieda 3** existujúcej media vrstvy. **D-100: migrácia potrebuje OK
/// druhého manažéra pred merge** (hlásané v MR). Rezervované na WI 58
/// pred prvým commitom (D-62: poradie verzií = poradie merge).
/// **Trinásťka (F18i rez 1, WI 60 / MYHSN-84):** aditívny stĺpec
/// `followup TEXT` na `fin_transaction` (MMEX „followup id“, doc 1018 §2.4).
/// `ADD COLUMN` bez defaultu — existujúce riadky sa neprepisujú, NULL je
/// „bez follow-up“. Žiadny publikovaný formát sa nemení; mení sa definícia
/// súčtu (feed), preto bump `FIN_PROJECTION_VERSION` 10 → 11. **D-100:
/// merge až po OK druhého manažéra.** Rezervované na WI 60 pred prvým
/// commitom (D-62); V12 patrila WI 58 (MR !79) a je už v `main`, takže
/// trinásťka nadväzuje bez medzery — rebrík `V1..=V14` je súvislý
/// (`apply_module_migrations`, D-62).
/// **Šestnástka (F19e-3, WI 263 / M1):** `fin_transfer_link` — tabuľa NÔH
/// podľa rozhodnutia #3243; je v `main` skôr, rebrík `V1..=V16` súvislý.
/// **Sedemnásťka (F20.1 rez 1, WI 262):** faktúry — `fin_invoice` +
/// `fin_invoice_item` (`invoices::MIGRATION_V17`). Číslo podľa poradia
/// mergeov (D-62, #3243): V16 patrila WI 263, faktúry idú na V17,
/// rebrík `V1..=V17` bez medzier.
/// Nové tabuľky, nie zmena existujúcich: žiadny publikovaný formát sa
/// nenaruší. Mení sa definícia súčtu (nové feedy), preto bump
/// `FIN_PROJECTION_VERSION` 12 → 13 a **rebuild, nie prepis dát** (D-35).
/// **D-100/D-147: merge až po OK druhého manažéra** (M1 #3237).
///
/// V18: `fin_project` + aditívne `project_id` na `fin_transaction`
/// (`projects::MIGRATION_V18`, F20.3 **WI 265**). Číslo podľa poradia
/// mergeov (D-62) — push až po merge 172 (V17 faktúry); ak skôr naskočí
/// iná migrácia, presčíslujeme. **Nemení čítania kníh (feed)** →
/// `FIN_PROJECTION_VERSION` nerastie (dôkaz v komentári migrácie).
/// **Devätnásťka (F20.2 rez 2, WI 267):** vydavky — `fin_expense` +
/// append-only `fin_expense_approval` + per-knihná `fin_setting`
/// (`expenses::MIGRATION_V19`). **D-153** viaže V19 na túto kartu a V18
/// patrí M2ho F20.3 projektom (`130!174`) — tie sú v `main` (merge
/// `e0bd81a`), takže rebrík je súvislý `1..=19` (stráž
/// `d62_finance_ladder_matches_schema_version`) a konštanta sedí na slote
/// 19 presne tak, ako sľubuje jej meno. Nové tabuľky, publikovaný formát
/// sa nemení; **mení sa definícia súčtu** (feedy `fin_expense`/
/// `fin_expense_approval`), preto bump `FIN_PROJECTION_VERSION` 13 → 14.
/// **D-100/D-147: merge až po OK druhého manažéra** (M2 #3267).
/// **Dvasaťka (F20.4 rez 2, WI 276):** prepojenie faktúr s platbami —
/// `fin_payment_link` (`payment_pairing::MIGRATION_V20`). Slot 20 podľa
/// D-62 (V19 je v maine skôr). **Písomné OK M2 #3365** (D-154/D-100/D-147
/// splnené): noha je dvojica (platba, faktúra), `PRIMARY KEY
/// (book_id, tx_id, invoice_id)` — jedna platba uhrádza viac faktúr,
/// čiastočné platby sedia v kľúči. Nová tabuľa: existujúce sa
/// neprepisujú, publikovaný formát sa nemení. **Mení sa definícia
/// súčtu** (feed `fin_payment_link`), preto bump `FIN_PROJECTION_VERSION`
/// 14 → 15 a **rebuild, nie prepis dát** (D-35).
/// **Dvasaťjedna (F20.7 G2a, WI 338):** **stav** upomienok —
/// `fin_reminder_log` (`reminder_log::MIGRATION_V21`). Slot 21 podľa D-62
/// (V20 patrÍ WI 276 a je v `main` skôr — `8c717ed`; **premerané pred
/// dokončením**, podmienka 1 písomného OK M2 #4201). **Písomné OK M2
/// #4201** (D-100): kľúč je `(book_id, invoice_id, generated_on, channel)`
/// a stĺpec sa menuje `generated_on`, **nie `sent_on`** — odosielanie ani
/// REST ruta v tejto karte nie sú, riadok vzniká pri generovaní a `sent_on`
/// by menom tvrdil niečo, čo sa nestalo (voľba (b) OK; dôvod je v hlavičke
/// modulu, nie tu). Nová tabuľa: existujúce sa neprepisujú, publikovaný
/// formát sa nemení. **Nemení definíciu súčtu** — tabuľa je **mimo logu
/// operácií** a nie je vo feede, preto `FIN_PROJECTION_VERSION`
/// **nerastie** (na rozdiel od V17/V19/V20; meria
/// `wi338_sucet_knihy_sa_po_zapise_nezmeni`). **Prísna cesta (peniaze):
/// merge až po OK druhého manažéra** (D-100 / D-120 / D-147) — autor
/// nezlučuje sám.
/// **Dvadsaťdva (F18k rez 1, WI 349):** majetok — `fin_asset`
/// (`assets::MIGRATION_V22`). Slot 22 podľa D-62 (V21 patrí WI 338 a je v
/// `main` skôr). Nová tabuľa + parciálny unikátny index mena
/// `WHERE trashed_at IS NULL` + index `(book_id, closed_at)`
/// (rozhodnutie riaditeľa **#4581**). **Aditívne:** existujúce
/// tabule ani publikovaný formát sa nemenia; dashboard sa v tomto reze
/// **neprepisuje**, schéma mu len pripravuje filter `trashed_at IS NULL`.
/// Kôš (`trashed_at`) je **oddelený** od uzavretia (`closed_at`) — dva fakty,
/// dva stĺpce, riadok sa nikdy nemaže (D-09/D-125). Na rozdiel od V21
/// (`fin_reminder_log`, mimo logu operácií) píše `fin_asset` **`apply_op`**,
/// preto `FIN_PROJECTION_VERSION` **rastie 15 → 16** a nie je to len schema
/// bump. **Prísna cesta (peniaze): merge až po OK druhého manažéra**
/// (D-100 / D-120 / D-147).
/// **Dvadsaťtri (F18l rez 1, WI 350):** investície — `fin_stock`, `fin_trade`,
/// `fin_price` (`investments::MIGRATION_V23`). Slot 23 podľa D-62 (V22 patrí
/// WI 349 a je v `main` skôr). Tvar schémy schválený **písomným OK M2 #4840**,
/// variant A: LOT je **stĺpec riadku nákupu** (`lot_id` + parciálny unikátny
/// index `WHERE lot_id IS NOT NULL`), žiadna tabuľa `fin_lot`; `closed_at` na
/// `fin_stock` **vynechaný** — doménový `CloseStock` dátum uzavretia nenesie.
/// Abecedy `trade_type`/`source` diktuje **doména** (`CashEffect::as_str()`/
/// `ALL`, `PriceSource::as_str()`/`ALL`; D-37), test
/// `wi350_ddl_kody_sedia_s_doménou` pinuje, že DDL nesie tou istú abecedu.
/// **Aditívne:** existujúce tabule ani publikovaný formát sa nemenia. Krok 1
/// tohto rezu je **schéma + feede + wipe/purge/count**; `OP_TYPES`, `gate_op`,
/// `pre_append_check`, `validate_shape` a `apply_op` doplní druhý rez — preto
/// `FIN_PROJECTION_VERSION` rastie 16 → 17 už tu (tri nové feede, definícia
/// súčtu sa zmenila; D-35: rebuild = recompute, nie prepis dát).
/// **Prísna cesta (peniaze): merge až po OK druhého manažéra**
/// (D-100 / D-120 / D-147).
/// **Dvadsaťštyri (WI 469, agregáty dokazujú):** kryce indexy
/// `fin_tx_cover` (V3) a `fin_tx_cat` (V14) dostávajú **`tx_id`**
/// (`accounts::MIGRATION_V24`). Slot 24 podľa D-62 (V23 patrí WI 350 a je v
/// `main` skôr). Dôvod je nameraný, nie estetický: predikát
/// `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS` (karty 443/448) je korelovaný
/// na `(l.book_id, l.tx_id)`, takže agregát potrebuje `t.tx_id` — a ten v
/// krycích indexoch nie je. `tx_id` nie je rowid, preto SQLite spadne z
/// `USING COVERING INDEX` na `USING INDEX` + dopĺňanie riadkov; namerané
/// plány `totals_sql`/`top_sql` (dashboard) aj agregátu projektov ukazujú
/// `SEARCH t USING INDEX fin_tx_list` / `fin_tx_cat` **bez COVERING**.
/// **Mení len indexy** — `DROP INDEX` + `CREATE INDEX` s rovnakým menom a
/// stĺpcami, `tx_id` navyše na konci; žiadna tabuľa, stĺpec, dáta ani
/// projekcia. `FIN_PROJECTION_VERSION` preto **nerastie** (18 ostáva):
/// kontrolný súčet knihy sa počíta z hodnôt stĺpcov, nie z indexov — tá
/// istá veta, ktorou V14 odôvodnila, že pridanie indexu je migrácia, nie
/// rebuild (D-35). Down je `accounts::MIGRATION_V24_DOWN` (neregistrovaný,
/// rebrík je dopredu). **Prísna cesta (peniaze): merge až po OK druhého
/// manažéra** (D-100 / D-120 / D-147).
/// **Dvadsaťpäť (WI 351):** uložené filtre transakcií — `fin_saved_filter`
/// (`saved_filters::MIGRATION_V25`). Slot 25 podľa D-62 (V24 patrí WI 469
/// a je v `main` skôr). Tvar schémy schválený **písomným OK riaditeľa**
/// (karta WI 351): DDL presne v schválenom znení, **bez vlastných
/// vylepšení** (žiadny `STRICT`, žiadne `CHECK` — doplniť ich môže len
/// ďalšie písomné OK). **Aditívne:** existujúce tabule ani publikovaný
/// formát sa nemenia. Tabuľa je **mimo logu operácií** — žiadna položka
/// `OP_TYPES`, žiadny `apply_op`, žiadny feed súčtu — preto
/// `FIN_PROJECTION_VERSION` **nerastie** (18 ostáva; tá istá veta, ktorou
/// V21 odôvodnila nemennosť súčtu pre `fin_reminder_log`, D-35: filter sa
/// op logom nesynchronizuje). Dáta knihy: `PURGE_SQL`/`COUNT_SQL`
/// počítajú (brána WI 295). **Prísna lane (migrácia): merge až po OK
/// druhého manažéra** (D-100 / D-120 / D-147).
/// **Dvadsaťšesť (WI 372, časť a):** daňové údaje strán —
/// `tax_data::MIGRATION_V26`. Slot 26 podľa D-62 (V25 patrí WI 351 a je v
/// `main` skôr; `git grep -l MIGRATION_V26` po všetkých `refs/remotes/origin`
/// dal pred registráciou 0 zásahov). **Aditívne:** štyri voliteľné stĺpce na
/// `fin_payee` (údaje protistrany, #5771) a `delivery_date` + osem
/// snímkových stĺpcov na `fin_invoice` (snímka daňových údajov oboch strán
/// v čase vystavenia, #5772 bod 1). Obe tabule sú `STRICT` — `ADD COLUMN`
/// voliteľného `TEXT` bez `DEFAULT` a bez cudzieho kľúča prechádza (merané
/// na `sqlite3` a dokázané každou binárkou, čo migráciu aplikuje).
/// Vlastné údaje **knihy** migráciu **nepotrebujú**: idú do `fin_setting`
/// pod kľúče `book.*` (#5771). `FIN_PROJECTION_VERSION` **rastie 18 → 19**,
/// lebo `fin_payee` aj `fin_invoice` už vo feede súčtu sú a pridanie
/// stĺpcov mení definíciu súčtu (D-35/D-59 — odôvodnenie pri konštante).
/// **Prísna lane (migrácia): merge až po OK druhého manažéra**
/// (D-100 / D-120 / D-147).
/// **Dvadsaťsedem (WI 532, D-100 rozhodnutie #6414 — návrh A):** bloček k
/// výdavku — `expense_attachments::MIGRATION_V27`. Slot 27 podľa D-62 (V26
/// patrí WI 372 a je v `main` skôr). **Aditívne:** nová STRICT tabuľka
/// `fin_expense_attachment` + dva indexy, žiadny ALTER existujúcich tabuliek.
/// Nová tabuľka je zmena schémy projekcie, nie prepis dát (D-35): rebuild
/// ju mažie a replay obnovuje z opy `expense_attachment_add`. Tabuľka je
/// **vo feede súčtu** (obsah knihy) → `FIN_PROJECTION_VERSION` rastie
/// 19 → 20. **Prísna lane (migrácia): merge až po OK druhého manažéra**
/// (D-100 / D-120 / D-147) — OK je písomné v rozhodnutí #6414.
/// **Dvadsaťosem (WI 536, D-100 OK #6507 možnosť B):** notifikácie
/// schvaľovania — `expense_reminder_log::MIGRATION_V28`. Slot 28 podľa D-62
/// (V27 patrí WI 532 a je v základni skôr; pri rebase prečíslovať per D-62 —
/// číslo určuje merge). **Aditívne:** len nová STRICT tabuľka
/// `fin_expense_reminder_log` + lookup index, `fin_reminder_log` zostáva bez
/// zmeny. Nová tabuľka je zmena schémy projekcie, nie prepis dát (D-35):
/// rebuild ju mažie (wipe list) a replay ju **neobnoví** — tabuľa je mimo
/// logu operácií (rovnako `fin_reminder_log`, D-178). **NIE je vo feede
/// súčtu** → `FIN_PROJECTION_VERSION` **nerastie** (20 ostáva; presne ten
/// istý argument ako pri V21). `OP_TYPES` ostáva na 62 — žiadne nové op.
/// **Prísna lane (migrácia): merge až po OK druhého manažéra** (D-100 /
/// D-120 / D-147) — OK je písomné v rozhodnutí riaditeľa #6507 (možnosť B).
/// **Dvadsaťdeväť (WI 539, D-100 OK #6508):** časovo obmedzený prístup roly
/// Účtovník — `fin_member.valid_until` (epoch ms, NULL = natrvalo/legacy).
/// Slot 29 podľa D-62 (V28 patrí WI 536 a je v základni skôr; pri rebase
/// prečíslovať per D-62 — číslo určuje merge). **Aditívne:** `ALTER TABLE
/// fin_member ADD COLUMN valid_until INTEGER` — žiadna nová tabuľa, žiadny
/// prepis dát existujúcich riadkov (legacy riadky dostanú NULL = natrvalo).
/// Down je `MIGRATION_V29_DOWN` (`DROP COLUMN`, SQLite ≥ 3.35 — bundled
/// rusqlite; verziu meria test `wi539_down_path_*`, podmienka 2 rozhodnutia
/// #6508). Stĺpec **nie je vo feede súčtu** (feed `fin_member` hashuje
/// explicitne len `public_key_hex, role`) → `FIN_PROJECTION_VERSION`
/// **nerastie** (20 ostáva; rozhodnuté testom `wi539_checksum_nezahna_
/// valid_until`, podmienka 3 rozhodnutia #6508). `OP_TYPES` ostáva na 62 —
/// `valid_until` je voliteľné pole v existujúcom op-e `member_add`.
/// **Prísna lane (migrácia): merge až po OK druhého manažéra** (D-100 /
/// D-120 / D-147) — OK je písomné v rozhodnutí riaditeľa #6508.
///
/// **WI 389 MR1 (rozhodnutie director-a #6783):** V30 —
/// `book_rates::MIGRATION_V30` zakladá per-knihovú kurzovú históriu
/// `fin_book_rate_history` (STRICT, `rate` kanonický TEXT nikdy REAL,
/// D-35). Slot 30 podľa D-62 (V29 patrí WI 539 a je v základni skôr;
/// číslo sa rezervuje až mergom). **Aditívne:** žiadny ALTER existujúcich
/// tabuliek. Nová tabuľka je zmena schémy projekcie → rebuildne sa a je
/// **vo feede súčtu** (opy `book_rate_upsert` ju píšu — obsah knihy,
/// #6783 bod 2) → `FIN_PROJECTION_VERSION` 20 → 21. Down je
/// `book_rates::MIGRATION_V30_DOWN` (neregistrovaný, rebrík je dopredu).
/// **Prísna lane (migrácia): merge až po OK druhého manažéra** (D-100 /
/// D-120 / D-147) — OK je písomné v rozhodnutí riaditeľa #6783.
pub const FIN_SCHEMA_VERSION: i64 = 31;

/// Verzia **projekcie** (D-35): mení sa pri akejkoľvek zmene logiky
/// `apply_op`/checksumu. Rebuild prepíše `fin_projection_meta` touto
/// hodnotou — test `f18a_rebuild_projection_matches_live_checksum` drží,
/// že rebuild je deterministický a verziu prepíše.
/// v2: `apply_member_add` normalizuje legacy role (`editor`/`viewer`) na
/// kanonické kódy päťrolíkovej matice a `apply_owner_transfer` pridáva
/// nový typ — log môže obsahovať obe, projekcia musí byť stabilná.
/// v5: do súčtu pribudol feed `fin_tx_split` (F18d rez 1) — definícia
/// súčtu sa zmenila, cache starých súčtov je neplatná a rebuild ju poči-
/// ta v novej definícii (rovnaký mechanizmus ako pri feedoch F18c/F18e).
/// Verzia definície projekcie/súčtu. **Bump 5 -> 6 (F18f):** `feed`
/// pridáva label tabuľky do hashu **aj vtedy, keď tabuľka nemá žiadne
/// riadky** (`h.update(label)` pred iteráciou), takže pridanie
/// `fin_field_def` / `fin_field_value` mení súčet **každej** knihy, nie len
/// tej s vlastnými poľami. Stará cache súčtov by teda tvrdila správnu
/// hodnotu, ktorú nikdy nevypočítala — presne to, čomu tento verzií bráni.
/// **Bump 6 -> 7 (F18c, MYHSN-78):** feed `fin_account` pridáva né stĺpce
/// (`favorite`, `icon`, `account_number`, `initial_date`). Zmena platí pre
/// každú knihu, aj keď sú polia NULL — definícia súčtu sa zmenila, preto
/// cache starých súčtov nesmie zostať platná (rovnaké odôvodnenie ako pri
/// F18f bump-e).
/// **Bump 7 -> 8 (F18e rez 1, WI 124):** do súčtu pribudol feed `fin_payee`.
/// Feed hashuje aj label prázdnej tabuľky, takže sa mení súčet **každej**
/// knihy — nie len tej, ktorá má príjemcov. Cache súčtov z definície 7 by
/// teda tvrdila hodnotu, ktorú pod novou definíciou nik nevypočítal.
/// **Bump 8 -> 9 (F18e rez 1, WI 56):** feed `fin_category` pridáva stĺpce
/// stromu (`parent_id`, `path`, `depth`). Zmena platí pre každú knihu s
/// kategóriami aj bez nich — definícia súčtu sa zmenila, a súčet, ktorý by
/// o strome nič netvrdil, by po rebuildu tvrdil správnu hodnotu aj pre
/// knihu s iným stromom. Cache starých súčtov preto nesmie zostať platná.
/// **Bump 9 -> 10 (F18g rez 1, WI 58):** do súčtu pribudol feed
/// `fin_attachment`. Feed hashuje aj label prázdnej tabuľky, takže sa
/// mení súčet **každej** knihy — cache súčtov z definície 9 by tvrdila
/// hodnotu, ktorú pod novou definíciou nik nevypočítal. Zmena definície
/// projekcie = **rebuild, nie migrácia** (D-35): dáta kníh sa neprepisujú,
/// rebuild z logu je spočíta znova.
/// **Bump 10 -> 11 (F18i rez 1, WI 60):** feed `fin_transaction` pridáva
/// stĺpec `followup`. Zmena platí pre každú knihu, aj keď sú hodnoty NULL
/// — definícia súčtu sa zmenila, a súčet, ktorý by o follow-up nič
/// netvrdil, by po rebuildu tvrdil správnu hodnotu aj pre knihu s inými
/// follow-up údajmi. Cache súčtov z definície 10 preto nesmie zostať
/// platná (rovnaké odôvodnenie ako pri bump-e 6 → 7 pre aditívne stĺpce
/// `fin_account`). Dáta sa opäť neprepisujú: rebuild = **recompute**, nie
/// migrácia (D-35).
/// **Bump 12 -> 13 (F20.1 rez 1, WI 262):** do súčtu pribudli feedy
/// `fin_invoice` a `fin_invoice_item`. Faktúry nie sú len nové čítacie
/// ústie — sú to **materializované tabuľky, ktoré píše `apply_op`**, a
/// súčet, ktorý by o nich nič netvrdil, by po rebuildu tvrdil správnu
/// hodnotu aj pre knihu s inými faktúrami (presne ten defekt, ktorý
/// meria `wi124_rebuild_z_logu_zahrna_prijemcov` pri príjemcoch). Feed
/// hashuje aj label prázdnej tabuľky, takže sa mení súčet **každej**
/// knihy — cache súčtov z definície 12 nesmie zostať platná. Dáta sa
/// neprepisujú: rebuild = recompute (D-35).
/// **Bump 13 → 14 (F20.2 rez 2, WI 267):** do súčtu pribúdajú feedy
/// `fin_expense` a `fin_expense_approval` — op-logom písané tabuľky, o
/// ktorých inak by rebuild nič netvrdil. `fin_setting` v feede **nie je**:
/// je to konfigurácia knihy, nie jej obsah (D-35/D-59). V čase tohto bumpu
/// bola write-less a preto ani vo wipe-liste rebuildu; od WI 278 ju píše
/// operácia `book_setting_set` a WI 372 (#5799) ju do wipe-listu pridal —
/// do feedu sa tým nedostala, lebo definícia obsahu sa tým nemení.
/// **Bump 14 → 15 (F20.4 rez 2, WI 276):** do súčtu pribúda feed
/// `fin_payment_link` — nohy prepojenia sú op-logom písaný obsah knihy, o
/// ktorom by inak rebuild nič netvrdil (rovnaký defekt meria
/// `wi124_rebuild_z_logu_zahrna_prijemcov`). Feed hashuje aj label
/// prázdnej tabuľky → mení sa súčet **každej** knihy, cache z definície 14
/// nesmie zostať platná. Dáta sa neprepisujú: rebuild = recompute (D-35).
/// **Bump 15 → 16 (F18k rez 1, WI 349):** do súčtu pribúda feed `fin_asset`.
/// Majetok **píše `apply_op`** (`asset_create`/`asset_update`/`asset_trash`
/// sú operácie v logu), teda je to obsah knihy odvoditeľný z logu — súčet,
/// ktorý by o ňom mlčal, by bol rovnaký pre knihu s imanim aj bez neho a
/// rebuild by tvrdil hodnotu, ktorú nik nevypočítal (ten istý defekt meria
/// `wi124_rebuild_z_logu_zahrna_prijemcov`). Proti-vzor V21 tu neplatí:
/// `fin_reminder_log` je **mimo logu operácií**. Feed hashuje aj label
/// prázdnej tabuľky → mení sa súčet **každej** knihy, cache z definície 15
/// nesmie zostať platná. Dáta sa neprepisujú: rebuild = recompute (D-35).
/// Dokazujú to `wi349_feed_fin_asset_zmeni_sucet` a
/// `wi349_rebuild_projekcie_sedi_s_zivou_projekciou`.
/// **Bump 16 → 17 (F18l rez 1, WI 350):** do súčtu pribúdajú feedy
/// `fin_stock`, `fin_trade` a `fin_price`. Dôvod je ten istý ako pri
/// `fin_asset` (15 → 16): tabule sú obsah knihy, ktorý bude písaný
/// `apply_op` (opy doplní druhý rez karty) — súčet, ktorý by o nich mlčal,
/// by bol rovnaký pre knihu s investíciami aj bez nich a rebuild by tvrdil
/// hodnotu, ktorú nik nevypočítal (ten istý defekt meria
/// `wi124_rebuild_z_logu_zahrna_prijemcov`). Proti-vzor V21 neplatí: tabule
/// **nie sú** mimo logu operácií. **Idempotencia dôvodom nie je** —
/// `fin_applied_op` vo feede nie je. Feed hashuje aj label prázdnej tabuľky
/// → mení sa súčet **každej** knihy, cache z definície 16 nesmie zostať
/// platná. Dáta sa neprepisujú: rebuild = recompute (D-35). Dokazuje to
/// `wi350_feed_sedi_s_projekcia_verzie`.
/// **Bump 17 → 18 (WI 443):** `apply_txn_transfer` od tohto rezu píše
/// väzbové riadky oboch nôh do `fin_transfer_link` tou istou write-cestou
/// ako `txn_create` + `transfer_link` (záväzné rozhodnutie riaditeľa na
/// karte — jediný `INSERT` v `transfer_link::apply_link_leg`, žiadna
/// druhá implementácia invariantu). Zmenila sa tým definícia toho, **čo
/// log vyprodukuje** (D-35: projekcia je čistý recompute), a karta bump
/// nariaďuje. **Úprimné rozlíšenie konvencie:** tabuľa je od V16 v
/// `COUNT_SQL` (purge delta), ale v **checksum feede nie je** — WI 263 sa
/// rozhodol „Nemení čítania kníh (feed) → bump nerastie“ (komentár V16).
/// Hodnota súčtu sa preto týmto bumpom **nemení**; bump zneplatní cache a
/// **backfill = rebuild**, ktorý prehrá log cez `apply_op` dopĺňajúci
/// väzby (nie samostatný kód). Karta bump žiada aj napriek nezmenenému
/// feedu — rozdiel oproti konvencii WI 263 je teda zámer a je hlásený v
/// MR. `FIN_SCHEMA_VERSION` (23) sa **nezvyšuje**: schéma
/// `fin_transfer_link` existuje od V16, karta nepridáva migráciu ani
/// stĺpec. Dokazujú testy `wi443_*` v `finance_wi90_transfer.rs`.
/// **Bump 18 → 19 (WI 372, časť a):** V26 pridáva stĺpce do dvoch tabúľ,
/// ktoré **už vo feede sú** — `fin_payee` (feed od WI 124, `payees.rs`,
/// 5 → 9 stĺpcov) a `fin_invoice` (feed od WI 262, `invoices.rs`,
/// 11 → 20 stĺpcov). Pridanie stĺpca do feedu **mení definíciu súčtu**:
/// súčet, ktorý by o daňových údajoch protistrany alebo o snímke vystavenej
/// faktúry mlčal, by bol rovnaký pre knihu s nimi aj bez nich — presne ten
/// defekt, ktorý meria `wi124_rebuild_z_logu_zahrna_prijemcov` (D-35).
/// Feed hashuje aj label prázdnej tabuľky, preto sa mení súčet **každej**
/// knihy a cache z definície 18 nesmie zostať platná (D-59). Dáta sa
/// neprepisujú: rebuild = recompute. Dokazujú testy `wi372_*` v binárke
/// `finance_wi372_payee_tax_data` (krok „stĺpec v feede bez bumpu“ drží
/// `wi372_feed_obsahuje_nove_stlpce_a_projekcia_19`).
/// **Bump 19 → 20 (WI 532, D-100 rozhodnutie #6414 — návrh A):** V27
/// zakladá tabuľku `fin_expense_attachment`, ktorá je obsah knihy a ide do
/// **nového feedu** (`expense_attachments::checksum_feed`, pridaný na
/// koniec — poradie feedov je súčasťou definície súčtu). Feed hashuje aj
/// label prázdnej tabuľky → definícia súčtu sa mení pre **každú** knihu a
/// cache z definície 19 nesmie zostať platná (D-59). Dáta sa neprepisujú:
/// rebuild = recompute.
/// **WI 539 (D-100 OK #6508, podmienka 3) — ROZHODNUTIE TESTOM: bump 20
/// NERASTIE:** V29 pridáva stĺpec `fin_member.valid_until`, ale feed
/// `fin_member` v [`compute_book_checksum`] hashuje **explicitne len**
/// `public_key_hex, role` (2 stĺpce) — nový stĺpec do súčtu nevniká, takže
/// sa nemení definícia súčtu ani hodnota starých súčtov. Dôkaz meria test
/// `wi539_checksum_nezahna_valid_until` (knihy s rôznym `valid_until` majú
/// identický checksum) a precedens je konvencia WI 263/WI 295: „feed sa
/// nemení → bump nerastie“. Keby valid_until do feedu patrilo, bump 20 → 21
/// by bol povinný — ale karta ho tam nepridáva (čas prístupu nie je obsah
/// knihy, ktorý by rebuild z logu dosvedčoval inak než živá projekcia).
/// **Bump 20 → 21 (WI 389 MR1, rozhodnutie director-a #6783 bod 2):** V30
/// zakladá `fin_book_rate_history` a kurzy z MMEX importu **píše op-log**
/// (`book_rate_upsert`) — sú to obsah knihy, nie referenčné dáta registeru
/// (na rozdiel od globálneho `fin_rate_history`, WI 136). Do súčtu pribúda
/// **nový feed** `book_rates::checksum_feed` (pridaný na koniec — poradie
/// feedov je súčasťou definície súčtu). Feed hashuje aj label prázdnej
/// tabuľky → definícia súčtu sa mení pre **každú** knihu a cache z
/// definície 20 nesmie zostať platná (D-59). Dáta sa neprepisujú: rebuild
/// = recompute; wipe rebuildu tabuľku maže a replay z logu ju obnovuje
/// (rovnaká doktrína ako `fin_expense_attachment`, WI 532).
pub const FIN_PROJECTION_VERSION: i64 = 21;

/// Sentinel „bez obmedz dátumu“. `as_of` sa v SQL porovnáva ako
/// `date <= ?`, preto prázdny reťazec **nie je** „bez obmedz“ — je to
/// filter, pod ktorým nesedí žiadny dátum a `SUM()` je NULL. Odtiaľ
/// pochádza defekt A (review M1, pozn. 1221): zoznam účtov ukázal iné
/// číslo než `/balance`. Všetky tri dvere preto používajú túto jednu
/// konštantu, nie literál.
pub const ALL_TIMES: &str = "9999-12-31";

/// D-64: meno parametra musí opisovať jeho obsah. Staré mená sa na drôte
/// **rušia bez aliasov**, lebo kontrakt ešte nemá žiadneho klienta.
///
/// Prečo 400 a nie tiché ignorovanie: axum neznámy parameter proste
/// prehliadne. Klient, čo pošle `after_date` na zoznam účtov, by dostal
/// prvú stranu a myslel by si, že stránkuje — tichá chyba je horšia ako
/// 400. Kód `unknown_query_param` a nové meno v správe robia opravu
/// jednoznačnú.
pub(crate) fn reject_retired_params(
    raw: Option<&str>,
    retired: &[(&str, &str)],
) -> Result<(), ApiError> {
    let Some(query) = raw else { return Ok(()) };
    for pair in query.split('&') {
        let key = pair.split('=').next().unwrap_or_default();
        for (old, new) in retired {
            if key == *old {
                return Err(ApiError::coded(
                    axum::http::StatusCode::BAD_REQUEST,
                    format!(
                        "parameter `{old}` sa nepoužíva (rozhodnutie D-64) — použite `{new}`"
                    ),
                    "unknown_query_param",
                ));
            }
        }
    }
    Ok(())
}

/// Strop veľkosti JSON textu operácie (obálka má vlastný strop; toto je
/// poistka proti enormnému `data`).
const MAX_OP_BYTES: usize = 64 * 1024;

/// Predpona názvu ledger kanála: `fin:<book_id>`. Názov kanála je v uzle
/// unikátny a `book_id` je UUID — mapping kniha ↔ kanál je teda derivovaný
/// zo názvu, bez ďalšej tabuľky (a bez tajomstva: názvy ledger kanálov
/// nikde nevystavujeme).
pub const LEDGER_PREFIX: &str = "fin:";

// --- migrácie (D-38: vlastné číslovanie, jadro sa neprepisuje) -----------

const MIGRATION_V1: &str = "
CREATE TABLE fin_book (
    book_id                 TEXT    NOT NULL PRIMARY KEY,
    name                    TEXT    NOT NULL,
    template                TEXT    NOT NULL,
    currency                TEXT    NOT NULL,
    currency_scale          INTEGER NOT NULL,
    fiscal_year_start_day   INTEGER NOT NULL,
    fiscal_year_start_month INTEGER NOT NULL,
    date_format             TEXT    NOT NULL,
    category_separator      TEXT    NOT NULL,
    default_txn_status      TEXT    NOT NULL,
    trash_retention_days    INTEGER NOT NULL,
    created_at              INTEGER NOT NULL,
    created_by              TEXT    NOT NULL,
    version                 INTEGER NOT NULL
) STRICT;
CREATE TABLE fin_member (
    book_id        TEXT NOT NULL,
    public_key_hex TEXT NOT NULL,
    role           TEXT NOT NULL,
    UNIQUE (book_id, public_key_hex)
) STRICT;
CREATE TABLE fin_category (
    book_id     TEXT NOT NULL,
    category_id TEXT NOT NULL,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL,
    UNIQUE (book_id, category_id)
) STRICT;
CREATE TABLE fin_applied_op (
    op_id       TEXT NOT NULL PRIMARY KEY,
    record_hash TEXT NOT NULL
) STRICT;
CREATE TABLE fin_projection_meta (
    book_id            TEXT NOT NULL PRIMARY KEY,
    projection_version INTEGER NOT NULL,
    checksum           TEXT NOT NULL
) STRICT;
CREATE INDEX fin_member_book ON fin_member (book_id);
CREATE INDEX fin_category_book ON fin_category (book_id);
";

/// **Migrácia v2 (doc 1018 §4):** zlúčenie troch rolí na päť. Kódy rolí sú
/// TEXT — migrácia prepisuje TEXT na TEXT, teda je čitateľná späť (žiadne
/// číselné mapovanie, ktoré by sa nedalo interpretovať bez tabuľky):
/// - `owner` zostáva (Vlastník),
/// - `editor` → `member` (Člen): editor bol "číta + budúce zápisy
///   transakcií"; v matici §4 zodpovedá Členovi, ktorý zapisuje do
///   povolených účtov. `accountant` by bol užší (len odsúhlasenie/
///   poznámky), `manager` širší (spravuje členov) — oboje by zmenilo
///   význam existujúcich záznamov, preto konzervatívne `member`.
/// - `viewer` → `reader` (Čitateľ): priama sémantická zhoda, len číta.
///
/// Nové role `manager`/`accountant` nemajú predchodcu — nikoho
/// nepovyšujeme automaticky (pridá ich výslovne owner/manager).
const MIGRATION_V2: &str = "
UPDATE fin_member SET role = 'member' WHERE role = 'editor';
UPDATE fin_member SET role = 'reader' WHERE role = 'viewer';
";

/// **Migrácia v4 (D-59, variant A):** cache kontrolného súčtu.
///
/// Dovtorajšie `touch_projection_meta` prepočítalo **celý** súčet pri každej
/// operácii, teda zápis bol lineárny s veľkosťou knihy a rebuild kvadratický
/// (merané: rebuild pri 2 000 transakciách 3,58 s). Odteraz zápis len zvýši
/// `projection_version` a **zneplatní** cache, a súčet sa počíta na požiadanie.
///
/// Stĺpec `checksum_version` hovorí, na ktorú `projection_version` sa uložený
/// súčet vzťahuje. Cache je platná práve vtedy, keď sa rovnajú — teda bump
/// `FIN_PROJECTION_VERSION` (zmena logiky projekcie, D-35) cache zneplatní
/// sám, bez ďalšieho mechanizmu. Hodnota `0` znamená „súčet sa ešte nepočítal“
/// a je neplatná vždy, lebo platné verzie sú od 1.
///
/// `ADD COLUMN` s `NOT NULL DEFAULT 0` je v SQLite kompatibilná zmena: existujúce
/// riadky dostanú `0`, teda „cache prázdna“, a prvý read súčet dopočíta.
const MIGRATION_V4: &str =
    "ALTER TABLE fin_projection_meta ADD COLUMN checksum_version INTEGER NOT NULL DEFAULT 0;";

/// **Migrácia V29 (WI 539, D-100 OK #6508):** časovo obmedzený prístup roly
/// Účtovník — `fin_member.valid_until` (epoch ms; `NULL` = natrvalo/legacy).
///
/// **Aditívna:** `ALTER TABLE fin_member ADD COLUMN` na existujúcej STRICT
/// tabuľke. `fin_member` je STRICT, ale `ADD COLUMN` voliteľného `INTEGER`
/// bez `DEFAULT` STRICT prechádza — novo pridaný stĺpec je voliteľný a
/// existujúce riadky dostanú `NULL` = legacy „natrvalo“. Žiadny prepis dát,
/// žiadna nová tabuľka. Stĺpec **nie je vo feede súčtu** (feed
/// `fin_member` hashuje explicitne `public_key_hex, role`) →
/// `FIN_PROJECTION_VERSION` nerastie (20; rozhodnuté testom, podmienka 3
/// rozhodnutia #6508). `OP_TYPES` ostáva na 62 — `valid_until` je voliteľné
/// pole v existujúcom op-e `member_add`, žiadny nový typ.
///
/// **Down** ([`MIGRATION_V29_DOWN`]) je `DROP COLUMN` — SQLite ≥ 3.35
/// (bundled rusqlite `libsqlite3-sys 0.39` balí SQLite novšie než 3.35;
/// verziu **meria test** `wi539_down_path_*` ako podmienka 2 rozhodnutia
/// #6508). Ak by bundled verzia klesla pod 3.35, fallback je rebuild
/// tabuľky (CREATE novej + INSERT SELECT + DROP starej + PRENAMES) — test
/// ho overí na prázdnej aj naplnenej DB.
const MIGRATION_V29: &str = "
ALTER TABLE fin_member ADD COLUMN valid_until INTEGER;
";

/// **Down k V29** — neregistrovaný v `migrations()` (rebrík je dopredu,
/// D-62); operačný návrat, ktorý meria test `wi539_down_path_*`
/// (podmienka 2 rozhodnutia #6508). `DROP COLUMN` vyžaduje SQLite ≥ 3.35;
/// staršie verzie by potrebovali rebuild tabuľky (viz [`MIGRATION_V29`]).
/// `pub` rovnako ako DOWN-y dcérskych modulov (`expense_attachments::
/// MIGRATION_V27_DOWN`) — test ho volá cez `finance::MIGRATION_V29_DOWN`.
pub const MIGRATION_V29_DOWN: &str = "
ALTER TABLE fin_member DROP COLUMN valid_until;
";

/// Inštancia modulu v registri (statická registrácia, žiadne dyn).
pub struct FinanceModule;
pub static FINANCE: FinanceModule = FinanceModule;

impl Module for FinanceModule {
    fn id(&self) -> ModuleId {
        FIN_ID
    }
    fn version(&self) -> i64 {
        FIN_SCHEMA_VERSION
    }
    fn api_version(&self) -> &'static str {
        "1"
    }
    fn min_client(&self) -> &'static str {
        "0.0.0"
    }
    fn name_i18n(&self) -> ModuleName {
        ModuleName {
            sk: "Financie",
            en: "Finance",
            de: "Finanzen",
        }
    }
    /// **F17b (MYHSN-72):** modul deklaruje limity, uzol ich číta z TOML
    /// (`[modules.finance]`) a runtime override a **podáva** ich bráne
    /// (`gate_op` → `attachments::gate`). Core dokument (modules.rs:139)
    /// presne toto predvídal: „Financie si prinesú … `attachment_max_bytes`“.
    /// Kvóta je **per kniha** (karta WI 58), nie per účet — per účet ostáva
    /// kvóta media vrstvy pre triedu 0 (`[media] max_bytes_per_account`).
    fn limits(&self) -> Vec<LimitSpec> {
        vec![
            LimitSpec {
                key: attachments::LIMIT_MAX_BYTES,
                default: attachments::DEFAULT_ATTACHMENT_MAX_BYTES,
                min: 1024,
                max: 64 * 1024 * 1024,
            },
            LimitSpec {
                key: attachments::LIMIT_MAX_BYTES_PER_BOOK,
                default: attachments::DEFAULT_ATTACHMENT_MAX_BYTES_PER_BOOK,
                min: 1024,
                max: 1 << 40,
            },
        ]
    }

    fn migrations(&self) -> Vec<ModuleMigration> {
        vec![
            ModuleMigration {
                version: 1,
                sql: MIGRATION_V1,
            },
            ModuleMigration {
                version: 2,
                sql: MIGRATION_V2,
            },
            ModuleMigration {
                version: 3,
                sql: accounts::MIGRATION_V3,
            },
            ModuleMigration {
                version: 4,
                sql: MIGRATION_V4,
            },
            ModuleMigration {
                // F18e rez 3 (MYHSN-80): štítky. Verzia je **5**, nie 4 —
                // štvorku obsadil MR s lenivým kontrolným súčtom (D-59),
                // ktorý sa zlúči skôr. Poradie verzií sa musí rovnať poradiu
                // merge: `apply_module_migrations` aplikuje len
                // `version > stored && version <= binary_version`, takže
                // nižšia verzia pridaná neskôr by sa **ticho preskočila**
                // a tabuľky štítkov by nikdy nevznikli.
                version: 5,
                sql: tags::MIGRATION_V5,
            },
            ModuleMigration {
                // F18d rez 1 (MYHSN-79): riadky rozdelenia nad `fin_transaction`.
                // Verzia 6 je **vyššia ako 5** a to nie je náhoda: poradie
                // verzií sa musí rovnať poradiu merge (D-62) — nižšia verzia
                // pridaná neskôr by sa ticho preskočila a tabuľka splitov by
                // nikdy nevznikla. V1–V5 sú publikované a nemenné: táto
                // migrácia nepridáva stĺpec do V3 tabuľky, len novú tabuľku,
                // teda žiadny publikovaný formát sa nemení.
                version: 6,
                sql: splits::MIGRATION_V6,
            },
            ModuleMigration {
                // F18f (MYHSN-81): vlastné polia. **Sedmička preto, lebo V6 je
                // rezervovaná pre F18d splits (D-72)** a tento MR sa musí
                // zlúčiť až po !47 — poradie verzií sa musí rovnať poradiu
                // merge, inak `apply_module_migrations` migráciu ticho
                // preskočí (D-62: ladder + hlasné zlyhanie testu).
                version: 7,
                sql: fields::MIGRATION_V7,
            },
            ModuleMigration {
                // F18c (MYHSN-78): aditívne stĺpce účtu. **Osmička** je voľná
                // (V7 patrila F18f) a je rezervovaná na WI 54 pred prvým
                // commitom, aby sa poradie verzií rovnalo poradiu merge (D-62).
                // `ALTER TABLE … ADD COLUMN` s konštantným DEFAULTOM je v
                // SQLite lacna operácia (prepíše schému, neprepisuje riadky) —
                // preto sa nebojím o veľkú knižnicu.
                version: 8,
                sql: accounts::MIGRATION_V8,
            },
            ModuleMigration {
                // F18b rez 2 (WI 136): meny + historické kurzy. **Deväťka**
                // je voľná (V8 patrila F18c) a je rezervovaná na WI 136 pred
                // prvým commitom — poradie verzií sa musí rovnať poradiu
                // merge (D-62), inak `apply_module_migrations` migráciu ticho
                // preskočí a tabuľky mien/shortov nikdy nevzniknú. Aditívna:
                // dve nové tabuľky + seed registra, žiadna publikovaná schéma
                // sa nemení. **D-100/D-120: peniaze + migrácia — merge až po
                // OK druhého manažéra, reportované v MR aj handoffe.**
                version: 9,
                sql: currencies::MIGRATION_V9,
            },
            ModuleMigration {
                // F18e rez 1 (MYHSN-80 / WI 124): príjemcovia. Táto karta si
                // pôvodne nárokovala **deväťku**, no WI 136 (meny a kurzy) ju
                // mal rezervovanú a zlúčil sa skôr — D-62 rozhoduje podľa
                // poradia merge, preto payee poskočil na **desiatku**. Dva rezy
                // pod jedným číslom by ladder rozbili:
                // `apply_module_migrations` berie `version > stored &&
                // version <= binary_version`, takže duplikát čísla by druhú
                // migráciu ticho prehltol. Aditívna — pridáva len novú
                // tabuľku, žiadny publikovaný formát sa nemení.
                version: 10,
                sql: payees::MIGRATION_V10,
            },
            ModuleMigration {
                // F18e rez 1 (MYHSN-80 / WI 56): vnorené kategórie —
                // materializovaná cesta. **Jedenásťka** je voľná (V10 patrila
                // payees, WI 124, zlúčená skôr) a je rezervovaná na WI 56 pred
                // prvým commitom — poradie verzií sa musí rovnať poradiu merge
                // (D-62), inak `apply_module_migrations` migráciu ticho
                // preskočí a stĺpce stromu by nikdy nevznikli. Aditívna:
                // `ADD COLUMN` s konštantným DEFAULTOM + backfill cesty
                // samého seba + index ciest; žiadny publikovaný formát sa
                // nemení, `fin_transaction.category_id` sa nesahá.
                version: 11,
                sql: categories::MIGRATION_V11,
            },
            ModuleMigration {
                // F18g rez 1 (MYHSN-82 / WI 58): prílohy transakcií —
                // tabuľka `fin_attachment` (väzba + kvóta per kniha).
                // **Dvanásťka** je voľná (V11 patrila WI 56) a je
                // rezervovaná na WI 58 pred prvým commitom (D-62).
                // Aditívna: nová tabuľka + indexy, žiadny publikovaný
                // formát sa nemení. **D-100: merge až po OK druhého
                // manažéra** — hlásané v MR aj handoffe.
                version: 12,
                sql: attachments::MIGRATION_V12,
            },
            ModuleMigration {
                // F18i rez 1 (MYHSN-84 / WI 60): hromadné odsúhlasenie +
                // follow-up údaj. **Trinásťka** je voľná (V12 patrila
                // WI 58, MR !79, zlúčená skôr) a je rezervovaná na WI 60
                // pred prvým commitom (D-62: poradie verzií = poradie
                // merge). Aditívna: `ADD COLUMN followup TEXT` bez
                // defaultu — existujúce riadky sa neprepisujú, žiadny
                // publikovaný formát sa nemení. Mení sa definícia súčtu
                // (feed `fin_transaction`), preto bump projekcie 10 → 11
                // a **rebuild, nie prepis dát** (D-35). **D-100: merge až
                // po OK druhého manažéra** — hlásané v MR.
                version: 13,
                sql: accounts::MIGRATION_V13,
            },
            ModuleMigration {
                // WI 65 (MYHSN-89 / F18n rez 3): covering index pre agregáciu
                // podľa kategórie. Dôvod je nameraný: bez neho je plán
                // `SEARCH t USING INDEX fin_tx_list (book_id=?)` +
                // `USE TEMP B-TREE FOR GROUP BY` a `fin_tx_list` neobsahuje
                // `category_id` -> 1M dopĺňaní riadkov z tabuľky,
                // **1,399 ms** oproti cieľu karty < 1 s. Mesačný report má
                // covering index a vyšiel 588 ms — rozdiel je v dopĺňaní,
                // nie v agregácii.
                //
                // Len index: kontrolný súčet sa počíta z hodnôt stĺpcov,
                // preto `FIN_PROJECTION_VERSION` nerastie a rebuild-test
                // ostáva na tom istom súčte (D-35 hovorí o schéme projekcie).
                //
                // **Kolízia vyriešená pri rebase:** WI 125 (MYHSN-156, MR !94)
                // mienila V14 (kôš kategórií), ale tento merge bol v maine skôr,
                // preto WI 125 prečíslovala na `categories::MIGRATION_V15` a
                // `FIN_SCHEMA_VERSION = 15` (D-62: poradie verzií = poradie
                // merge). Nikdy nie `-X ours` na riadku s verziou alebo dĺžkou arrayu.
                version: 14,
                sql: accounts::MIGRATION_V14_TX_CAT_INDEX,
            },
            ModuleMigration {
                // F18e rez 2 (WI 125): `category_trash` (D-09 — disable
                // nemaže). **Pätnásťka**, nie štrnásťka: V14 už patrí WI 65
                // (covering index, MR !100) a ten je v maine skôr. D-62:
                // poradie verzií = poradie merge, prečíslava ten, čo splýva druhý.
                // Aditívna: `ADD COLUMN trashed_on TEXT` bez defaultu —
                // existujúce riadky sa neprepisujú, žiadny publikovaný
                // formát sa nemení. **Mení sa definícia súčtu** (feed
                // `fin_category` pribúda stĺpec), preto bump projekcie
                // 11 -> 12 a **rebuild, nie prepis dát** (D-35).
                // **Prísna cesta (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120) — autor nezlučuje sám.
                version: 15,
                sql: categories::MIGRATION_V15,
            },
            ModuleMigration {
                // WI 263 (F19e-3): `fin_transfer_link` — tabuľa NÔH prevodu
                // podľa záväznej úpravy M2 v rozhodnutí #3243 (karta WI 263):
                // jeden riadok na nohu, dva riadky na `link_id` (A→B, B→A);
                // PK `(book_id, tx_id)` DB-enforced zakazuje dvojité viazanie
                // nohy v OBOCH slotoch — žiadna bránová dobrá vôľa.
                // `trashed_on` aditívne hneď pri CREATE (D-09). **Šestnástka**
                // (D-62): V15 patrÍ WI 125 a je v maine skôr; ladder V16 je
                // priradený tomuto rezu v #3243 — M2 berie V17 (faktúry).
                // **Nemení čítania kníh (feed)** → `FIN_PROJECTION_VERSION`
                // nerastie (karta WI 263: bump len ak sa menia feed).
                // **Prísna cesta (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120) — autor nezlučuje sám.
                version: 16,
                sql: transfer_link::MIGRATION_V16,
            },
            ModuleMigration {
                // F20.1 rez 1 (WI 262): faktúry — `fin_invoice` +
                // `fin_invoice_item` (STRICT), druhovo citlivá unikátnosť
                // čísla (dva parciálne indexy issued/received, M1 #3237).
                // **Sedemnásťka** (D-62, #3243): V16 patrila WI 263 a je v
                // maine skôr; rebrík `V1..=V17` súvislý (stráž
                // `d62_finance_ladder_matches_schema_version`).
                // Nové tabuľky: existujúce sa neprepisujú, žiadny
                // publikovaný formát sa nemení. **Mení sa definícia súčtu**
                // (feedy `fin_invoice`/`fin_invoice_item`), preto bump
                // projekcie 12 -> 13 a **rebuild, nie prepis dát** (D-35).
                // **Prísna cesta (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147; OK M1 #3237) — autor nezlučuje sám.
                version: 17,
                sql: invoices::MIGRATION_V17,
            },
            ModuleMigration {
                // F20.3 (WI 265): projekty a nákladové strediská —
                // `fin_project` (STRICT, druhovo citlivá unikátnosť mena
                // parciálnym indexom) + aditívne `project_id` na
                // `fin_transaction`. **Osemnásťka** (D-62): číslo podľa
                // poradia mergeov — push až po merge 172 (V17 faktúry);
                // ak skôr naskočí iná migrácia, presčíslujeme. Ladder
                // `V1..=V18` bez dier (stráž
                // `d62_finance_ladder_matches_schema_version`).
                // Nová tabuľa + aditívny stĺpec: existujúce sa neprepisujú.
                // **Nemení čítania kníh (feed)** → `FIN_PROJECTION_VERSION`
                // nerastie — `fin_project` sa do súčtu nepridáva a feed
                // `fin_transaction` má pevný zoznam stĺpcov bez
                // `project_id` (dôkaz v komentári migrácie; vzor WI 263).
                // **Prísna cesta (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147) — autor nezlučuje sám.
                version: 18,
                sql: projects::MIGRATION_V18,
            },
            ModuleMigration {
                // F20.2 rez 2 (WI 267): vydavky — `fin_expense` +
                // append-only `fin_expense_approval` + per-knihná
                // konfigurácia `fin_setting` (odklon od karty: na maine
                // `fin_setting` nebola). **D-153** viaže V19 na túto kartu,
                // V18 patrí M2ho F20.3 projektom (`130!174`); tie sú v
                // `main` (merge `e0bd81a`), preto rebrík súvislý
                // `V1..=V19` bez dier (stráž
                // `d62_finance_ladder_matches_schema_version`) a táto
                // konštanta sedí presne na slote, sľubovanom jej menom.
                // Nové tabuľky: existujúce sa neprepisujú, publikovaný
                // formát sa nemení. **Mení sa definícia súčtu** (feedy
                // `fin_expense`/`fin_expense_approval`), preto bump
                // projekcie 13 -> 14 a **rebuild, nie prepis dát** (D-35).
                // **Prísna cesta (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147; OK M2 #3267) — autor nezlučuje sám.
                version: 19,
                sql: expenses::MIGRATION_V19,
            },
            ModuleMigration {
                // F20.4 rez 2 (WI 276): prepojenie faktúr s platbami —
                // `fin_payment_link` (STRICT). **Dvasaťka** (D-62): V19
                // patrÍ WI 267 a je v maine skôr; rebrík `V1..=V20` súvislý
                // (stráž `d62_finance_ladder_matches_schema_version`).
                // Znenie DDL schválené **písomným OK M2 #3365** (D-154):
                // noha je dvojica (platba, faktúra), `PRIMARY KEY
                // (book_id, tx_id, invoice_id)` — jedna platba uhrádza viac
                // faktúr a čiastočné platby sedia v kľúči; parciálny
                // unikátny index drží živú nohu raz, kôš ju uvoľní z indexu
                // ale nie z PK (#3243). Nová tabuľa: existujúce sa
                // neprepisujú, publikovaný formát sa nemení. **Mení sa
                // definícia súčtu** (feed `fin_payment_link`), preto bump
                // projekcie 14 -> 15 a **rebuild, nie prepis dát** (D-35).
                // **Prísna cesta (peniaze): OK druhého manažéra #3365**
                // (D-100 / D-120 / D-147 / D-154) — autor nezlučuje sám.
                version: 20,
                sql: payment_pairing::MIGRATION_V20,
            },
            ModuleMigration {
                // F20.7 G2a (WI 338): **stav** upomienok — append-only
                // `fin_reminder_log`. **Dvasaťjedna** (D-62): V20 patrÍ
                // WI 276 a je v maine skôr (`8c717ed`); rebrík `V1..=V21`
                // súvislý drží stráž
                // `d62_finance_ladder_matches_schema_version`.
                // Znenie DDL schválené **písomným OK M2 #4201** (D-100):
                // stĺpec `generated_on` (nie `sent_on` — odosielanie je
                // mimo tejto karty, riadok vzniká pri generovaní),
                // `sent_on` nullable a nezapisovaný, a **jediný**
                // constraint je PK `(book_id, invoice_id, generated_on,
                // channel)` — `INSERT OR IGNORE` by ticho prehltol aj
                // akýkoľvek iný (podmienka 6). Nová tabuľa: existujúce sa
                // neprepisujú, publikovaný formát sa nemení. **Nemení
                // definíciu súčtu** — tabuľa je mimo logu operácií a nie
                // je vo feede, preto `FIN_PROJECTION_VERSION` **nerastie**
                // (dôkaz: `wi338_sucet_knihy_sa_po_zapise_nezmeni`; vzor
                // WI 263/WI 265, ktoré feed tiež nepridali).
                // **Prísna cesta (peniaze): OK druhého manažéra #4201**
                // (D-100 / D-120 / D-147) — autor nezlučuje sám.
                version: 21,
                sql: reminder_log::MIGRATION_V21,
            },
            ModuleMigration {
                // F18k rez 1 (WI 349): **majetok** — `fin_asset`
                // (`assets::MIGRATION_V22`). Slot 22 podľa D-62 (V21 patrí
                // WI 338 a je v `main` skôr). Dôvody tvaru — prečo `CHECK`
                // na kódy, prečo parciálny unikátny index mena, prečo
                // `trashed_at` **oddelený** od `closed_at` (#4581) a prečo
                // index `(book_id, closed_at)` — sú v hlavičke
                // `assets::MIGRATION_V22`. Rozdiel oproti V21: táto tabuľa
                // **je** písaná `apply_op` (`asset_*` sú operácie v logu),
                // preto pribúda feed, `FIN_PROJECTION_VERSION` rastie
                // 15 → 16 a tabuľa je vo wipe-liste rebuildu — **rebuild,
                // nie prepis dát** (D-35). **Prísna cesta (peniaze): merge
                // až po OK druhého manažéra** (D-100 / D-120 / D-147).
                version: 22,
                sql: assets::MIGRATION_V22,
            },
            ModuleMigration {
                // F18l rez 1 (WI 350, krok 1): **investície** — `fin_stock`,
                // `fin_trade`, `fin_price` (`investments::MIGRATION_V23`).
                // Slot 23 podľa D-62 (V22 patrí WI 349 a je v `main` skôr).
                // Tvar schémy schválený **písomným OK M2 #4840**, variant A:
                // LOT je stĺpec riadku nákupu (`lot_id` + parciálny unikátny
                // index `WHERE lot_id IS NOT NULL`), žiadna tabuľa `fin_lot`;
                // `closed_at` na `fin_stock` vynechaný (doménový `CloseStock`
                // dátum nenesie); abecedy `trade_type`/`source` diktuje
                // doména (D-37). Dôvody tvaru sú v hlavičke
                // `investments::MIGRATION_V23`. Tabule budú písané `apply_op`
                // (opy doplní druhý rez karty), preto pribúdajú feedy,
                // `FIN_PROJECTION_VERSION` rastie 16 → 17 a tabule sú vo
                // wipe-liste rebuildu — **rebuild, nie prepis dát** (D-35).
                // **Prísna cesta (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147).
                version: 23,
                sql: investments::MIGRATION_V23,
            },
            ModuleMigration {
                // WI 469 (agregáty dokazujú): kryce indexy `fin_tx_cover` (V3)
                // a `fin_tx_cat` (V14) dostávajú **`tx_id`**. Slot 24 podľa
                // D-62 (V23 patrí WI 350 a je v `main` skôr). Dôvod je
                // nameraný: predikát `EXCLUDE_LIVE_TRANSFER_LEGS` (443/448) je
                // korelovaný na `(l.book_id, l.tx_id)`, agregát preto potrebuje
                // `t.tx_id` — a ten v indexoch nie je. `tx_id` nie je rowid,
                // takže SQLite spadne z `USING COVERING INDEX` na `USING INDEX`
                // + dopĺňanie riadkov (tá istá trieda chyby, ktorú meral WI 65
                // rez 3). Mení **len indexy**: rovnaké mená, rovnaké stĺpce,
                // `tx_id` navyše na konci; žiadna tabuľa, stĺpec, dáta ani
                // projekcia → `FIN_PROJECTION_VERSION` **nerastie** (D-35:
                // index nie je schéma projekcie). Dôvody sú v hlavičke
                // `accounts::MIGRATION_V24`, down je `MIGRATION_V24_DOWN`
                // (neregistrovaný — rebrík je dopredu). **Prísna cesta
                // (peniaze): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147).
                version: 24,
                sql: accounts::MIGRATION_V24,
            },
            ModuleMigration {
                // **WI 351:** uložené filtre transakcií — `fin_saved_filter`
                // (`saved_filters::MIGRATION_V25`). Tvar schémy schválený
                // **písomným OK riaditeľa** (karta WI 351): DDL presne v
                // schválenom znení, **bez vlastných vylepšení** (žiadny
                // `STRICT`, žiadne `CHECK` — doplniť ich môže len ďalšie
                // písomné OK). Slot 25 podľa D-62 (V24 patrí WI 469 a je v
                // `main` skôr). Tabuľa je **mimo logu operácií**: žiadna
                // položka `OP_TYPES`, žiadny `apply_op`, žiadny feed súčtu —
                // `FIN_PROJECTION_VERSION` preto **nerastie** (18 ostáva;
                // D-35: filter sa op logom nesynchronizuje — tá istá veta,
                // ktorou V21 odôvodnila nemennosť súčtu pre
                // `fin_reminder_log`). Dáta knihy: `PURGE_SQL`/`COUNT_SQL`
                // počítajú (brána WI 295, podmienka 6). **Prísna lane
                // (migrácia): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147).
                version: 25,
                sql: saved_filters::MIGRATION_V25,
            },
            ModuleMigration {
                // **WI 372 (časť a):** daňové údaje strán
                // (`tax_data::MIGRATION_V26`). Slot 26 podľa D-62 (V25 patrí
                // WI 351 a je v `main` skôr) — pred registráciou overené na
                // všetkých `refs/remotes/origin`: `git grep -l MIGRATION_V26`
                // = 0 zásahov. **Aditívne:** `fin_payee` + 4 voliteľné
                // stĺpce (údaje protistrany, #5771), `fin_invoice` +
                // `delivery_date` a 8 snímkových stĺpcov oboch strán
                // (#5772 bod 1). Vlastné údaje knihy migráciu nemajú —
                // idú do `fin_setting` pod kľúče `book.*`. Obe tabule sú
                // `STRICT`, `ADD COLUMN` voliteľného `TEXT` bez `DEFAULT`
                // prechádza (merané). Nové stĺpce idú do feedu oboch tabúľ
                // → `FIN_PROJECTION_VERSION` 18 → 19 (D-35/D-59).
                // **Prísna lane (migrácia): merge až po OK druhého manažéra**
                // (D-100 / D-120 / D-147).
                version: 26,
                sql: tax_data::MIGRATION_V26,
            },
            ModuleMigration {
                // **WI 532 (D-100, rozhodnutie #6414 — návrh A):** bloček k
                // výdavku — `expense_attachments::MIGRATION_V27`. Slot 27
                // podľa D-62 (V26 patrí WI 372 a je v `main` skôr).
                // **Aditívne:** len nová STRICT tabuľka + dva indexy,
                // žiadny ALTER existujúcich tabuliek. Nová tabuľka je zmena
                // schémy projekcie (D-35): rebuildne sa; feed
                // `fin_expense_attachment` mení definíciu súčtu → bump
                // `FIN_PROJECTION_VERSION` 19 → 20. Down je
                // `expense_attachments::MIGRATION_V27_DOWN` (neregistrovaný,
                // rebrík je dopredu). **Prísna lane (migrácia): merge až po
                // OK druhého manažéra** (D-100 / D-120 / D-147) — OK je
                // písomné v rozhodnutí riaditeľa #6414 (návrh A).
                version: 27,
                sql: expense_attachments::MIGRATION_V27,
            },
            ModuleMigration {
                // **WI 536 (D-100 OK #6507, možnosť B):** notifikácie
                // schvaľovania — `expense_reminder_log::MIGRATION_V28`.
                // Slot 28 podľa D-62 (V27 patrí WI 532 a je v základni skôr;
                // pri rebase prečíslovať per D-62 — číslo určuje merge).
                // **Aditívne:** len nová STRICT tabuľka
                // `fin_expense_reminder_log` + lookup index, `fin_reminder_log`
                // (V21) zostáva bez zmeny. Tabuľa je **mimo logu operácií**
                // (rovnako `fin_reminder_log`, D-178): rebuild ju mažie
                // (wipe list) a replay ju neobnoví; nie je vo feede súčtu,
                // preto `FIN_PROJECTION_VERSION` **nerastie** (20 ostáva) a
                // `OP_TYPES` zostáva na 62 — žiadne nové op. Down je
                // `expense_reminder_log::MIGRATION_V28_DOWN` (neregistrovaný,
                // rebrík je dopredu). **Prísna lane (migrácia): merge až po
                // OK druhého manažéra** (D-100 / D-120 / D-147) — OK je
                // písomné v rozhodnutí riaditeľa #6507 (možnosť B).
                version: 28,
                sql: expense_reminder_log::MIGRATION_V28,
            },
            ModuleMigration {
                // **WI 539 (D-100 OK #6508):** časovo obmedzený prístup roly
                // Účtovník — `fin_member.valid_until` (`MIGRATION_V29`).
                // Slot 29 podľa D-62 (V28 patrí WI 536 a je v základni skôr;
                // pri rebase prečíslovať per D-62 — číslo určuje merge).
                // **Aditívne:** `ALTER TABLE fin_member ADD COLUMN
                // valid_until INTEGER` (epoch ms, NULL = natrvalo/legacy),
                // žiadna nová tabuľka, žiadny prepis dát. Stĺpec nie je vo
                // feede súčtu (feed hashuje explicitne `public_key_hex,
                // role`) → `FIN_PROJECTION_VERSION` **nerastie** (20
                // ostáva; rozhodnuté testom `wi539_checksum_nezahna_
                // valid_until`, podmienka 3 #6508). `OP_TYPES` ostáva na
                // 62 — `valid_until` je voliteľné pole v `member_add`.
                // Down je `MIGRATION_V29_DOWN` (neregistrovaný, rebrík je
                // dopredu); `DROP COLUMN` meria test `wi539_down_path_*`
                // (podmienka 2 #6508). **Prísna lane (migrácia): merge až
                // po OK druhého manažéra** (D-100 / D-120 / D-147) — OK je
                // písomné v rozhodnutí riaditeľa #6508.
                version: 29,
                sql: MIGRATION_V29,
            },
            ModuleMigration {
                // **WI 389 MR1 (rozhodnutie director-a #6783):** per-
                // knihová kurzová história — `book_rates::MIGRATION_V30`.
                // Slot 30 podľa D-62 (V29 patrí WI 539 a je v základni
                // skôr; pri rebase prečíslovať per D-62 — číslo určuje
                // merge; director číslo rezervuje až merge-om).
                // **Aditívne:** len nová STRICT tabuľka
                // `fin_book_rate_history` + lookup index, žiadny ALTER
                // existujúcich tabuliek. `rate` je kanonický desatinný
                // TEXT, nikdy REAL (D-35). Nová tabuľka je zmena schémy
                // projekcie (D-35): rebuildne sa; feed `fin_book_rate_
                // history` mení definíciu súčtu → bump
                // `FIN_PROJECTION_VERSION` 20 → 21 (kurzy píše op-log
                // `book_rate_upsert` — obsah knihy, #6783 body 1–2). Down
                // je `book_rates::MIGRATION_V30_DOWN` (neregistrovaný,
                // rebrík je dopredu). **Prísna lane (migrácia): merge až
                // po OK druhého manažéra** (D-100 / D-120 / D-147) — OK
                // je písomné v rozhodnutí riaditeľa #6783.
                version: 30,
                sql: book_rates::MIGRATION_V30,
            },
            ModuleMigration {
                // **WI 569 (MYHSN-102, F18i učiace sa rules):** úložisko
                // pravidiel rozpoznania príjemcu/kategórie — tabuľka
                // `fin_rule` (vzor, cieľ payee/kategória, priorita,
                // zapnuté, zdroj manual|learned, počet použitia, časy).
                // **Jednička-tri-tridsať** je voľná (V30 patrila
                // book_rates, zlúčená skôr) a je rezervovaná pred prvým
                // commitom (D-62). Aditívna: nová tabuľka + index, žiadny
                // publikovaný formát sa nemení. **Prísna lane (migrácia):
                // merge až po OK druhého manažéra** (D-100 / D-120).
                version: 31,
                sql: payee_rules::MIGRATION_V31,
            },
        ]
    }
    fn ws_kinds(&self) -> Vec<u8> {
        vec![RecordKind::FinOp.code()]
    }
    /// **MYHSN-131:** práva routov — pozri [`REST_RIGHTS`]. Množica musí
    /// sedieť s [`ROUTES`] (enumerčný test mainu to stráža).
    fn rest_rights(&self) -> Vec<RestRightSpec> {
        REST_RIGHTS.to_vec()
    }
    /// **Štruktúrna** validácia bez stavu (D-37): JSON obálka operácie,
    /// UUID `op_id`/`book_id`, známy typ, kladné `ts`, hex64 `by`,
    /// kanonická desatinná `amount` (max 8 desatinných — D-35 strop
    /// vlastných mien). Stavové pravidlá (členstvo, role, verzie, škála
    /// meny) rieši [`pre_append_check`] — to už potrebuje úložňu.
    ///
    /// `limits` (signatúra traitu od F17b/MYHSN-72): štruktúrna validácia
    /// limity nepotrebuje — tie sú **stavové** (kvóta príloh per kniha) a
    /// rieši ich brána `gate_op` → `attachments::gate`, ktorá ich dostáva
    /// od volajúceho (WS aj REST). Modul si konfiguráciu sám nečíta
    /// (sans-IO, F17b).
    fn validate_op(&self, env: &Envelope, _limits: &ModuleLimits) -> Result<(), ModuleOpError> {
        let op = match env.payload() {
            Ok(Payload::FinOp { op }) => op,
            _ => return Err(ModuleOpError::new("fin.op: payload nie je FinOp")),
        };
        if op.len() > MAX_OP_BYTES {
            return Err(ModuleOpError::new(format!(
                "fin.op: prevadzkuje {MAX_OP_BYTES} bajtov"
            )));
        }
        parse_op(&op).map(|_| ())
    }
}

// --- SQL pre export/purge/count (adapter v `super::module_sql`) ----------

/// Export: knihy deterministicky zoradené (záchrana dát pred purgeom, D-36).
pub const EXPORT_SQL: &str =
    "SELECT book_id, name, template, currency, currency_scale, version FROM fin_book ORDER BY book_id";
/// Purge: zmaže **dáta** modulu (viac tabuliek naraz — `module_exec`
/// používa `execute_batch`). Stav modulu sa nemení (D-36); ledger kanály
/// a ich log ostávajú (log patrí jadru, purge maže **dáta modulu**).
///
/// **`media` sa nemaže — a nie je to prehliadnutie (WI 301).** Bajty príloh
/// žijú v media vrstve, `attachment_add` je operácia v logu a rebuild ju
/// replayuje; bez blobu by rebuild obnovil riadok `fin_attachment` ukazujúci
/// na `media_id` bez bajtov — príloha vymenovateľná, ale nečitateľná.
/// (Rovnakú logiku už má per-knihový rebuild wipe: `fin_attachment` mažie,
/// lebo inak by replay narazil na PRIMARY KEY — WI 58.) Disk preto po purgu
/// rastie vedome. Upratovanie osirotených blobov musí byť vedomé si logu
/// (zmazať len blob, ktorého `attachment_add` už v archíve nie je) a je to
/// samostatná karta. Stráž: `tests/finance_wi295_purge_attachments.rs`,
/// `wi301_purge_nezmaze_bloby_media_prezivaju`.
pub const PURGE_SQL: &str = "
DELETE FROM fin_book;
DELETE FROM fin_member;
DELETE FROM fin_category;
DELETE FROM fin_account;
DELETE FROM fin_transaction;
DELETE FROM fin_tx_split;
-- WI 263 (F19e-3): väzby nôh sú dáta knihy ako split rows — purge bez nich
-- by zanechal osamotené nohy a replay `txn_create` by narazil na PK.
DELETE FROM fin_transfer_link;
DELETE FROM fin_tx_tag;
DELETE FROM fin_tag;
-- F18e rez 1 (WI 124): príjemcovia. Purge knihy je iný zásah ako D-36
-- zrušenie príjemcu — tu ide o odstránenie celého obsahu knihy.
DELETE FROM fin_payee;
-- F18f: hodnoty pred definíciami — nie preto, že by FK bránilo (SQLite
-- nebráni bez `PRAGMA foreign_keys`), ale aby medzistav po purgu
-- neobsahoval osirotené hodnoty.
DELETE FROM fin_field_value;
DELETE FROM fin_field_def;
-- F20.1 rez 1 (WI 262): faktúry. Položky **pred** faktúrou — nie preto, že
-- by FK bránilo (SQLite nebráni bez `PRAGMA foreign_keys`), ale aby
-- medzistav po purgu neobsahoval osirotené položky (rovnaké pravidlo ako
-- `fin_field_value` pred `fin_field_def`).
DELETE FROM fin_invoice_item;
DELETE FROM fin_invoice;
-- F20.3 (WI 265): projekty a nákladové strediská. `project_id` na
-- transakciách sa mazať nemusí — zmizne spolu s celou knihou
-- (`fin_transaction` je vyššie), a D-36 kôš tu nie je: purge maže
-- obsah knihy naraz.
DELETE FROM fin_project;
-- F20.2 rez 2 (WI 267): vydavky. Rozhodnutia **pred** vydavkom — osirotené
-- rozhodnutia by v medzistave po purgu nemali k čomu sa viazať (rovnaké
-- pravidlo ako `fin_invoice_item` pred `fin_invoice`). `fin_setting` je
-- konfigurácia knihy naradená používateľom — purge zmazáva celý obsah
-- knihy, takže patrí sem (na rozdiel od globálneho registra WI 136).
-- **WI 532 (D-100 #6414):** bločky výdavkov sú dáta knihy (V27) viazané na
-- `book_id` a na výdavok — purge bez nich by zanechal osirotené riadky a
-- replay `expense_attachment_add` by narazil na PRIMARY KEY (rovnaká
-- logika ako per-knihový rebuild wipe, WI 58). Bloby v media vrstve
-- purge **nechá** (WI 301 — rovnaký dôvod ako pri `fin_attachment`).
-- Brána WI 295 je schema-driven: bez tohto riadku zčervenie sama.
DELETE FROM fin_expense_attachment;
DELETE FROM fin_expense_approval;
DELETE FROM fin_expense;
DELETE FROM fin_setting;
-- F20.4 rez 2 (WI 276): nohy prepojenia sú dáta knihy ako väzby nôh (V16)
-- — purge bez nich by zanechal osamotené nohy a replay `payment_link_create`
-- by narazil na PK `(book_id, tx_id, invoice_id)`.
DELETE FROM fin_payment_link;
-- **WI 338 (F20.7 G2a):** riadky upomienok sú dáta knihy (V21) — viazané na
-- `book_id`, nie na živú faktúru (žiadny FK; D-36 kôš nesmie zanechať
-- sirotka). Purge bez nich by zanechal osirotené riadky s `book_id`, ktorý
-- už neexistuje, a ďalší purge by ich znova počítal. Brána WI 295
-- (`wi295_brana_kompletnosti_fin_tabuliek`) je schema-driven: bez tohto
-- riadku zčervenie sama.
DELETE FROM fin_reminder_log;
-- **WI 536 (D-100 OK #6507):** riadky upomienok schvaľovania sú dáta knihy
-- (V28) — viazané na `book_id`, nie na živý výdavok (žiadny FK; D-36 kôš
-- nesmie zanechať sirotka). Presne ten istý argument ako `fin_reminder_log`:
-- purge bez nich by zanechal osirotené riadky s `book_id`, ktorý už
-- neexistuje. Brána WI 295 (`wi295_brana_kompletnosti_fin_tabuliek`) je
-- schema-driven: bez tohto riadku zčervenie sama.
DELETE FROM fin_expense_reminder_log;
-- **WI 351:** uložené filtre sú dáta knihy (V25) viazané na `book_id` a
-- `owner_hex`. Purge bez nich by zanechal osirotené riadky s `book_id`,
-- ktorý už neexistuje — tá istá logika ako `fin_reminder_log` (aj Ona je
-- mimo logu operácií, ale je to dáta knihy). Brána WI 295 je
-- schema-driven: bez tohto riadku zčervenie sama.
DELETE FROM fin_saved_filter;
-- **WI 349 (F18k rez 1):** majetok je dáta knihy (V22) viazané na `book_id`.
-- Purge bez neho by zanechal osirotené riadky a replay `asset_create` by
-- narazil na PRIMARY KEY `(book_id, asset_id)` — tá istá logika ako per-
-- knihový rebuild wipe. D-09 tu nie je prekážka: purge maže obsah knihy
-- naraz (WI 295), kôš je režim **vnútri** živého života knihy.
DELETE FROM fin_asset;
-- **WI 350 (F18l rez 1, krok 1):** investície sú dáta knihy (V23) viazané na
-- `book_id`. Ceny a obchody sa mažú **pred** akciou — nie preto, že by FK
-- bránilo (SQLite nebráni bez `PRAGMA foreign_keys`), ale aby medzistav po
-- purgu neobsahoval osirotené obchody/ceny (tá istá logika poradia ako
-- `fin_invoice_item` pred `fin_invoice`). Purge bez nich by zanechal
-- osirotené riadky s `book_id`, ktorý už neexistuje, a replay by neskôr
-- narazil na PRIMARY KEY `(book_id, stock_id)` / `(book_id, trade_id)` —
-- tá istá logika ako per-knihový rebuild wipe. Brána WI 295 je
-- schema-driven: bez týchto riadkov zčervenie sama.
DELETE FROM fin_price;
DELETE FROM fin_trade;
DELETE FROM fin_stock;
-- **WI 295:** prílohy sú dáta knihy (V12, WI 58) — väzba aj kvóta per kniha
-- žijú v projekcii `fin_attachment`. Purge bez nich zanechá osirotené riadky
-- s `book_id`, ktorý už neexistuje, a kvóta per kniha prežije; replay
-- `attachment_add` by narazil na PRIMARY KEY — tá istá logika, prečo per-
-- knihový rebuild wipe `fin_attachment` mažie (WI 58). Kompletnosť drží
-- brána: `tests/finance_wi295_purge_attachments.rs`.
DELETE FROM fin_attachment;
-- **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy sú
-- dáta knihy (V30) — viazané na `book_id` a píše ich op `book_rate_upsert`
-- z importu MMEX. Purge bez nich by zanechal osirotené riadky s `book_id`,
-- ktorý už neexistuje, a replay `book_rate_upsert` by narazil na PRIMARY
-- KEY `(book_id, pair, date, source)` — tá istá logika ako per-knihový
-- rebuild wipe (WI 58). **Výnimka WI 136 tu neplatí:** globálny ECB
-- register `fin_rate_history` purge zmiešať sa nesmie, ale `fin_book_
-- rate_history` nie je register — je to obsah knihy, ktorý používateľovi
-- patrí. Brána WI 295 je schema-driven: bez tohto riadku zčervenie sama.
DELETE FROM fin_book_rate_history;
-- **WI 569 (MYHSN-102, F18i učiace sa rules):** rules rozpoznania
-- príjemcu/kategórie sú dáta knihy (V31) — viazané na `book_id`; soft
-- reference na `fin_payee`/`fin_category` (žiadny FK). Purge bez nich by
-- zanechal osirotené riadky s `book_id`, ktorý už neexistuje, a replay
-- `rule_create` by narazil na PRIMARY KEY `(book_id, rule_id)` — tá istá
-- logika ako per-knihový rebuild wipe (WI 58). Brána WI 295 je
-- schema-driven: bez tohto riadku zčervenie sama.
DELETE FROM fin_rule;
DELETE FROM fin_applied_op;
DELETE FROM fin_projection_meta;
-- WI 136 (F18b rez 2): `fin_currency` a `fin_rate_history` tu **nie sú**
-- zámerne — sú to globálne referenčné údaje (register ISO 4217, verejné
-- ECB kurzy), nie dáta modulu naradené používateľom. Purg modulu má
-- zmazať používateľské dáta; vymazať register by znehodnotil samotný
-- modul (každá kniha potrebuje škály) a kurzy sa dajú znova naimportovať.
-- `COUNT_SQL` preto tiež nepočíta ich riadky: delta pred/za purgom musí
-- zostať 0, inak by testy f18c/f18d padli na 156 semenoch registra.
";
/// Súčet riadkov všetkých tabuliek modulu (delta pred/za purge).
/// Referenčné tabuľky WI 136 nie sú započítané — pozri komentár v
/// [`PURGE_SQL`].
pub const COUNT_SQL: &str = "SELECT \
    (SELECT COUNT(*) FROM fin_book) + (SELECT COUNT(*) FROM fin_member) \
  + (SELECT COUNT(*) FROM fin_category) + (SELECT COUNT(*) FROM fin_applied_op) \
  + (SELECT COUNT(*) FROM fin_projection_meta) \
  + (SELECT COUNT(*) FROM fin_account) + (SELECT COUNT(*) FROM fin_transaction) \
  + (SELECT COUNT(*) FROM fin_tag) + (SELECT COUNT(*) FROM fin_tx_tag) \
  + (SELECT COUNT(*) FROM fin_payee) \
  + (SELECT COUNT(*) FROM fin_tx_split) \
  + (SELECT COUNT(*) FROM fin_transfer_link) \
  + (SELECT COUNT(*) FROM fin_field_def) + (SELECT COUNT(*) FROM fin_field_value) \
  + (SELECT COUNT(*) FROM fin_invoice) + (SELECT COUNT(*) FROM fin_invoice_item) \
  + (SELECT COUNT(*) FROM fin_project) \
  + (SELECT COUNT(*) FROM fin_expense) + (SELECT COUNT(*) FROM fin_expense_approval) \
  + (SELECT COUNT(*) FROM fin_setting) \
  + (SELECT COUNT(*) FROM fin_payment_link) \
  + (SELECT COUNT(*) FROM fin_reminder_log) \
  + (SELECT COUNT(*) FROM fin_expense_reminder_log) \
  + (SELECT COUNT(*) FROM fin_saved_filter) \
  + (SELECT COUNT(*) FROM fin_asset) \
  + (SELECT COUNT(*) FROM fin_stock) + (SELECT COUNT(*) FROM fin_trade) \
  + (SELECT COUNT(*) FROM fin_price) \
  + (SELECT COUNT(*) FROM fin_attachment) \
  + (SELECT COUNT(*) FROM fin_expense_attachment) \
  + (SELECT COUNT(*) FROM fin_book_rate_history) \
  + (SELECT COUNT(*) FROM fin_rule)";

// --- routy (jediný zdroj pravdy, rovnako ako u `hello`) -------------------

pub const ROUTES: &[(&str, Method)] = &[
    ("/m/finance/ping", Method::GET),
    ("/m/finance/books", Method::GET),
    ("/m/finance/books", Method::POST),
    ("/m/finance/books/{b}", Method::GET),
    ("/m/finance/books/{b}/settings", Method::GET),
    ("/m/finance/books/{b}/settings", Method::PUT),
    ("/m/finance/books/{b}/members", Method::GET),
    ("/m/finance/books/{b}/members", Method::POST),
    ("/m/finance/books/{b}/members/{acct}", Method::DELETE),
    ("/m/finance/books/{b}/owner-transfer", Method::POST),
    // **F18p (MYHSN-91):** záloha / stiahnutie archívu / obnova do novej
    // knihy — test `f17a`-vzor overí, že aj tieto cesty brána kryje.
    // **WI 353 (F18p slice 2):** `backup/run` = plánovaná záloha s
    // deterministickým id `sched-<dátum>`; statický úsek `run` vedľa
    // dynamickej `{id}` — matchit 0.8 dáva statickému prednosť (drží test
    // `wi353_run_ruta_neskonci_v_backup_id`).
    ("/m/finance/books/{b}/backup", Method::POST),
    ("/m/finance/books/{b}/backup/run", Method::POST),
    ("/m/finance/books/{b}/backup/{id}", Method::GET),
    ("/m/finance/books/restore", Method::POST),
    // F18c rez B (MYHSN-78): účty a transakcie
    ("/m/finance/books/{b}/accounts", Method::GET),
    ("/m/finance/books/{b}/accounts", Method::POST),
    ("/m/finance/books/{b}/accounts/{a}", Method::GET),
    ("/m/finance/books/{b}/accounts/{a}", Method::PUT),
    ("/m/finance/books/{b}/accounts/{a}", Method::DELETE),
    ("/m/finance/books/{b}/accounts/{a}/balance", Method::GET),
    ("/m/finance/books/{b}/transactions", Method::GET),
    ("/m/finance/books/{b}/transactions", Method::POST),
    // F18d rez 2 (MYHSN-79): detail transakcie — jediné miesto, kde na drôt
    // patrí pole `splits` (zoznam úmyselne ostáva bez nich, pozri `get_txn`).
    ("/m/finance/books/{b}/transactions/{t}", Method::GET),
    ("/m/finance/books/{b}/transactions/{t}", Method::PUT),
    ("/m/finance/books/{b}/transactions/{t}", Method::DELETE),
    ("/m/finance/books/{b}/transactions/{t}/restore", Method::POST),
    // **F18i rez 2 (WI 60):** hromadné odsúhlasenie. Statický segment
    // `reconcile` spolkoexistuje s parametrom `{t}` o tri riadky vyššie —
    // axum 0.8 (matchit) volí statickú vetvu skôr ako parameter a metódy sa
    // nelíšia (POST tu, GET/PUT/DELETE tam), takže sa routy navzájom
    // nekolidujú. Rovnaký vzor už v tabuľke je: `/books/restore` (POST)
    // vedľa `/books/{b}` (GET).
    ("/m/finance/books/{b}/transactions/reconcile", Method::POST),
    // **WI 203 (trieda defektu !120):** obe routy sú v `router()` od svojich
    // MR (`transactions/report` = WI 65 F18n rez 2, `dashboard` = WI 64 F18m
    // rez 1), ale záznam v `ROUTES`/`REST_RIGHTS` chýbal — stráž
    // `wi203_router_and_routes_table_match_exactly_finance` to chytila.
    // Parametrické cesty: uzol aj tak dosadí východzie `Authenticated`
    // (fail-closed D-36), doplnenie je zrovnania deklarácie so skutočnosťou,
    // nie zmena správania.
    ("/m/finance/books/{b}/transactions/report", Method::GET),
    ("/m/finance/books/{b}/dashboard", Method::GET),
    // WI 90 (F18 cross-book): prevod medzi knihami — `b` je **zdrojová**
    // kniha, cieľová kniha je v tele dopytu (`to_book_id`).
    ("/m/finance/books/{b}/transfers", Method::POST),
    // F18e rez 3 (MYHSN-80): stitky
    ("/m/finance/books/{b}/tags", Method::GET),
    ("/m/finance/books/{b}/tags", Method::POST),
    ("/m/finance/books/{b}/tags/{t}", Method::PUT),
    ("/m/finance/books/{b}/tags/{t}", Method::DELETE),
    ("/m/finance/books/{b}/tags/{t}/merge", Method::POST),
    ("/m/finance/books/{b}/transactions/{t}/tags", Method::POST),
    ("/m/finance/books/{b}/transactions/{t}/tags/{g}", Method::DELETE),
    // F18e rez 1 (MYHSN-80 / WI 124): prijemcovia — slovník knihy
    ("/m/finance/books/{b}/payees", Method::GET),
    ("/m/finance/books/{b}/payees", Method::POST),
    ("/m/finance/books/{b}/payees/{p}", Method::PUT),
    ("/m/finance/books/{b}/payees/{p}", Method::DELETE),
    // **WI 339 (F18e rez 4):** zlúčenie príjemcu — `{p}` je ZDROJ, cieľ
    // nesie telo (`{"into": "<uuid>"}`). Rovnaký tvar ako `tags/{t}/merge`,
    // aby FE mal jednu abecedu pre obe zlúčenia. Aditívne: existujúce
    // payee routy sa nemenia.
    ("/m/finance/books/{b}/payees/{p}/merge", Method::POST),
    // F18e rez 1 (MYHSN-80 / WI 56): **vzory príjemcov ako hľadaná
    // operácia** — žiadna entita vzoru, len čítanie ledgera s keyset
    // stránkovaním. Aditívne: existujúce payee routy sa nemenia.
    ("/m/finance/books/{b}/payees/search", Method::GET),
    // **WI 569 (MYHSN-102, F18i učiace sa rules):** úložisko pravidiel —
    // CRUD pod knihou. Zápis len Owner/Manager (matica rolí v
    // `role_allows`); čítanie ktokoľvek z členov. Aditívne: existujúce
    // payee routy sa nemenia.
    ("/m/finance/books/{b}/rules", Method::GET),
    ("/m/finance/books/{b}/rules", Method::POST),
    ("/m/finance/books/{b}/rules/{r}", Method::PUT),
    ("/m/finance/books/{b}/rules/{r}", Method::DELETE),
    // F18e rez 1 (MYHSN-80 / WI 56): vnorené kategórie — strom s
    // materializovanou cestou a agregácia podstromu bez rekurzie.
    ("/m/finance/books/{b}/categories", Method::GET),
    ("/m/finance/books/{b}/categories", Method::POST),
    ("/m/finance/books/{b}/categories/{c}/move", Method::POST),
    ("/m/finance/books/{b}/categories/{c}/aggregate", Method::GET),
    // **WI 168 (MYHSN-80):** premenovanie kategórie. `PUT` na samotnom
    // zdroji (nie `POST …/rename`) — rovnaký vzor ako `PUT /fields/{f}`
    // o riadok nižšie a `PUT /transactions/{t}`: atribút entity mení PUT,
    // zmenu vzťahu/umiestnenia má vlastnú cestu (`…/move`). Aditívne:
    // GET na tejto ceste neexistoval, takže žiadnu existujúcu routu
    // neprepisujeme.
    ("/m/finance/books/{b}/categories/{c}", Method::PUT),
    ("/m/finance/books/{b}/categories/{c}", Method::DELETE),
    // **WI 215:** obnova kategórie z koša. `POST …/restore` posiela
    // existujúcu invertovanú operáciu (`category_trash` s `trashed_on: null`,
    // D-09) — žiadny nový OP_TYPE, žiadne nové právo. Statický segment
    // `restore` stojí vedľa `move`/`aggregate`, matchit sa stretáva bez
    // kolízie (rovnaký argument ako pri `…/move` vyššie).
    ("/m/finance/books/{b}/categories/{c}/restore", Method::POST),
    // **F18j rez 3 (MYHSN-85 / WI 61):** čítací pohľad na rozpočty (sken
    // logu, keyset quadrupliou). Aditívne — jediná nová GET cesta rezu.
    ("/m/finance/books/{b}/budgets", Method::GET),
    // **WI 336 (F18j, karta 336):** zápis rozpočtov nad **existujúcimi** opmi
    // `budget_set`/`budget_delete` (WI 61) — žiadny nový op, žiadna migrácia.
    // `PUT` stojí na **kolekcii** (nie `/{id}`): existujúci GET je len
    // kolekciový a `budget_id` nesie operácia sama v `data` (WS kontrakt,
    // `validate_shape` → `req_uuid`) — REST telo mapuje 1:1 na payload opu
    // (D-37). `DELETE` na `/{id}`: payload `budget_delete` je práve
    // `{budget_id}`, parameter cesty je celé `data` (vzor `payees/{p}`).
    ("/m/finance/books/{b}/budgets", Method::PUT),
    ("/m/finance/books/{b}/budgets/{id}", Method::DELETE),
    // F18f rez 1 (MYHSN-81): vlastné polia — definície a hodnoty
    ("/m/finance/books/{b}/fields", Method::GET),
    ("/m/finance/books/{b}/fields", Method::POST),
    ("/m/finance/books/{b}/fields/{f}", Method::PUT),
    ("/m/finance/books/{b}/fields/{f}", Method::DELETE),
    ("/m/finance/books/{b}/field-values", Method::GET),
    ("/m/finance/books/{b}/fields/{f}/values", Method::PUT),
    ("/m/finance/books/{b}/fields/{f}/values", Method::DELETE),
    // F18h rez 3 (WI 59): čítacia cesta plánov (sken logu, keyset
    // `(created_seq, plan_id)`) a spúšť scheduleru. **Aditívne.**
    // **WI 337 (F18h):** `PUT …/plans` = tenká REST brána nad existujúcim
    // `plan_create` (ID nesie operácia — `validate_shape` vyžaduje
    // `plan_id` v `data`, uzol ho negeneruje; item GET `…/plans/{id}`
    // neexistuje, preto PUT na kolekcii, nie na item ceste — rovnaký
    // argument ako pri `payees/{p}`). `DELETE …/plans/{id}` = `plan_delete`,
    // payload je práve `{plan_id}` (rovnaký vzor ako `DELETE …/payees/{p}`).
    // `plan_update` neexistuje (PLAN_OP_TYPES sú práve dva) a karta zakazuje
    // nový op; spúšťanie plánov zostáva serverom riadené (WI 176) —
    // `POST …/plans/run` sa nemení.
    ("/m/finance/books/{b}/plans", Method::GET),
    ("/m/finance/books/{b}/plans", Method::PUT),
    ("/m/finance/books/{b}/plans/{id}", Method::DELETE),
    ("/m/finance/books/{b}/plans/run", Method::POST),
    // **WI 344 (F20.7 G2b, D-178):** vstupeň upomienok. `POST …/reminders/run`
    // je beh nad celou knihou pre **referenčný deň** (cron operátora, nie
    // časovač v procese — rovnaký vstupeň ako `plans/run`), `GET
    // …/reminders` je čítanie `fin_reminder_log` pre FE schránku. Statický
    // segment `run` spolkoexistuje s kolekciovou GET routou — rovnaký vzor
    // ako `plans` / `plans/run` o šesť riadkov vyššie. **Aditívne**, žiadny
    // nový `fin.op`, žiadna migrácia (tabuľu založila V21 vo WI 338).
    ("/m/finance/books/{b}/reminders", Method::GET),
    ("/m/finance/books/{b}/reminders/run", Method::POST),
    // **WI 536 (D-100 OK #6507):** vstupeň upomienok schvaľovania —
    // `POST …/expense-reminders/run` je beh nad čakajúcimi výdavkami pre
    // **referenčný deň** (rovnaký vzor ako `reminders/run` / `plans/run`).
    // Samostatná trasa, nie rozširenie `reminders/run`: fakturačný beh má
    // reportovú zmluvu pinovanú testami WI 344 a tá sa nemení (aditívnosť,
    // akú má migrácia V28). Statický úsek `expense-reminders` je vlastný
    // segment — kolízia s `{b}`/`{id}` nevzniká (matchit 0.8; stráž
    // `wi203_router_and_routes_table_match_exactly_finance`). **Aditívne:**
    // žiadny `fin.op`, tabuľu založila V28.
    ("/m/finance/books/{b}/expense-reminders/run", Method::POST),
    // **WI 351:** uložené filtre transakcií — tri cesty. Statický úsek
    // `saved-filters` stojí vedľa dynamickej `{t}`/`{a}` vetvy rovnako ako
    // `invoices`/`projects` (matchit 0.8 dáva statickému prednosť, kolízia
    // nenastáva — stráž `wi203_router_and_routes_table_match_exactly_finance`).
    // **Aditívne:** žiadna existujúca cesta sa nemení, žiadny `fin.op`
    // (tabuľa je mimo logu operácií, V25).
    ("/m/finance/books/{b}/saved-filters", Method::GET),
    ("/m/finance/books/{b}/saved-filters", Method::POST),
    ("/m/finance/books/{b}/saved-filters/{filter_id}", Method::DELETE),
    // **Podmienka #5690/5:** `POST …/use` je jediná cesta, ktorá píše
    // `last_used_at`. Bez nej by stĺpec bol dekorácia v DDL.
    ("/m/finance/books/{b}/saved-filters/{filter_id}/use", Method::POST),
    // F18g rez 1 (MYHSN-82 / WI 58): prílohy transakcií. **Aditívne** —
    // binárny obsah naďalej slúži media vrstva (`POST /media`), tieto
    // cesty len viažu (trieda 3) / odvážu (trash, D-09) a vypíšu
    // projekciu s keysetom `(created_at, attachment_id)`.
    ("/m/finance/books/{b}/transactions/{t}/attachments", Method::GET),
    ("/m/finance/books/{b}/transactions/{t}/attachments", Method::POST),
    ("/m/finance/books/{b}/attachments", Method::GET),
    ("/m/finance/books/{b}/attachments/{a}", Method::DELETE),
    // **WI 101 (D-82, rez 1):** samostatný kanál zálohy/obnovy príloh
    // (archív blobov, nie logu — finbak v1 sa nemení). Statické úseky
    // `backup`/`restore` sú súrodenci dynamickej `{a}` — matchit 0.8 to
    // dovoľuje a statický má prednosť (rovnaký vzor ako
    // `/m/finance/books/restore` vedľa `/m/finance/books/{b}`).
    ("/m/finance/books/{b}/attachments/backup", Method::POST),
    ("/m/finance/books/{b}/attachments/backup/{id}", Method::GET),
    ("/m/finance/books/{b}/attachments/restore", Method::POST),
    // F18b rez 2 (WI 136): meny a kurzy. **Globálne referenčné cesty** —
    // nie pod `{b}`, lebo register ISO 4217 ani ECB kurzy nie sú dáta
    // knihy (pozri hlavičku `currencies`). Aditívne: žiadna existujúca
    // cesta sa nemení (backward compat).
    ("/m/finance/currencies", Method::GET),
    ("/m/finance/rates", Method::GET),
    ("/m/finance/rates/ecb", Method::POST),
    // **WI 66 (F18o):** routa report buildera je `router()` od MR !122, ale
    // záznam v `ROUTES`/`REST_RIGHTS` chýbal — stráž
    // `wi203_router_and_routes_table_match_exactly_finance` to chytila
    // (trieda defektu !120). Rovnaký vzor ako `transactions/report` (WI 65)
    // a `dashboard` (WI 64): roly strážime v module, uzol overí reláciu.
    ("/m/finance/books/{b}/transactions/report/build", Method::GET),
    // **WI 251 (F19):** náhľad importu — upload súboru, detekcia formátu,
    // štruktúrovaný náhľad **bez zápisu**. Statický segment `import`
    // susedí s parametrickými cestami (`/books/{b}/...`); matchit
    // uprednostní statický segment, kolízia nenastáva (rovnaký vzor ako
    // `transactions/reconcile` vs. `transactions/{t}`, F18i rez 2).
    ("/m/finance/books/{b}/import/preview", Method::POST),
    // **WI 255 (F19d, D-144):** commit importu — tenká REST brána nad
    // existujúcou write-knižnicou `finance::mmex_import::import_mmb`
    // (WI 250): jedna transakcia, idempotencia cez `op_id` +
    // `fin_applied_op` (D-35), rollback, audit cez `records`/`fin.op`.
    // Handler je v dcérskom module `finance_import_commit`; statický
    // úsek `import` už v ceste je (preview), kolízia nenastáva.
    ("/m/finance/books/{b}/import/commit", Method::POST),
    // **WI 300 (G5e, #3809):** vrátenie importnej dávky — tenká REST brána
    // nad knižnicou `finance::mmex_import::undo_import`. Dávka sa ruší
    // naraz (guard dependencií + kompenzácie v jednej transakcii), preto
    // jediné dvere sú REST; WS odmieta `import_undo_ws_unsupported`
    // (`pre_append_check`). Handler je v dcérskom module
    // `finance_import_undo`; statický úsek `import` už v ceste je.
    ("/m/finance/books/{b}/import/undo", Method::POST),
    // **WI 567 (MYHSN-101, bod 1):** report zhody importnej dávky + export
    // `?format=json|csv|pdf`. Statický úsek `import` je už v ceste
    // (preview/commit/undo/convert), `{batch_id}` je dynamický segment —
    // matchit 0.8 dáva prednosť statickému `report` pred prípadnou
    // kolíziou. Handler je v dcérskom module `finance_import_report`;
    // derivácia je v knižnici `mmex_import::import_report` (D-100 — žiadna
    // nová tabuľka, žiadna migrácia). Roly stráži matica `role_allows`
    // (akcia `import_report` = rovnaká hladina ako `import_undo`:
    // Vlastník + Správca).
    ("/m/finance/books/{b}/import/report/{batch_id}", Method::GET),
    // **WI 555 (F21-B, doc 1267 §6):** konverzia súboru cez doplnok +
    // dočasný `converted_ref` (TTL 10 min). Statický úsek `import` je už
    // v ceste (preview/commit/undo), kolízia nenastáva. Handler je v
    // dcérskom module `finance_plugin_convert`; rolu stráži matica
    // `role_allows` (akcia `plugin_convert` = rovnaká hladina ako
    // `import_preview`: Vlastník + Správca).
    ("/m/finance/books/{b}/import/convert", Method::POST),
    // **WI 252 (F19, D-64):** export knihy (CSV/QIF/OFX/XML/.mmb). Statický
    // úsek `export` je súrozenec dynamickej `{t}` rovnako ako
    // `transactions/reconcile` či `attachments/backup` — matchit 0.8 dáva
    // statickému prednosť. Handler je v dcérskom module
    // `finance_book_export`; práva (owner + Správca) stráži matica
    // `role_allows`, uzol overí reláciu.
    ("/m/finance/books/{b}/export", Method::GET),
    // **WI 534:** mesačný balík pre účtovníka (ZIP). `accountant-package`
    // je statický úsek v ceste za `{b}/export` — matchit 0.8 dáva
    // statickému prednosť (precedens `/invoices/aging`), kolízia s
    // dynamickými `{t}`/`{a}` nenastáva. Handler je v dcérskom module
    // `finance_export_package`; práva sú tie isté ako pri `/export`
    // (`export` = owner + Správca, stráži `role_allows`).
    ("/m/finance/books/{b}/export/accountant-package", Method::GET),
    // **WI 262 (F20.1 rez 1):** faktúry. `invoices` je statický úsek vedľa
    // dynamickej `{t}`/`{a}` rovnako ako `transactions/reconcile` či
    // `attachments/backup` — matchit 0.8 dáva statickému prednosť, kolízia
    // nenastáva. Čítanie smie aj Čitateľ (roly strážime v module, uzol
    // overí reláciu — D-37), zápis len Vlastnik/Spravca/Účtovník
    // (`role_allows`). Handler je v dcérskom module `rest_invoices`.
    ("/m/finance/books/{b}/invoices", Method::GET),
    ("/m/finance/books/{b}/invoices", Method::POST),
    ("/m/finance/books/{b}/invoices/{id}", Method::GET),
    ("/m/finance/books/{b}/invoices/{id}", Method::PUT),
    // **WI 340:** PDF dokladu — o úsek dlhšia cesta, kolízia s `{id}` nenastá.
    ("/m/finance/books/{b}/invoices/{id}/pdf", Method::GET),
    // **WI 530:** aging faktúr — statický úsek `aging` na mieste dynamickej
    // `{id}`; matchit 0.8 dáva statickému prednosť (rovnaký vzor ako
    // `/books/restore` vedľa `/books/{b}`), kolízia nenastáva. Čítanie smie
    // aj Čitateľ (roly strážime v module — D-37). **Aditívne**, žiadny
    // `fin.op`, žiadna migrácia. Handler je v dcérskom module
    // `rest_invoice_aging`.
    ("/m/finance/books/{b}/invoices/aging", Method::GET),
    // **WI 265 (F20.3):** projekty a nákladové strediská. `projects` je
    // statický úsek vedľa dynamickej `{t}`/`{a}` rovnako ako `invoices` —
    // matchit 0.8 dáva statickému prednosť, kolízia nenastáva. Čítanie
    // smie aj Čitateľ (roly strážime v module — D-37), zápis len
    // Vlastnik/Spravca/Účtovník (`role_allows`). Handler je v dcérskom
    // module `rest_projects`.
    ("/m/finance/books/{b}/projects", Method::GET),
    ("/m/finance/books/{b}/projects", Method::POST),
    ("/m/finance/books/{b}/projects/{id}", Method::GET),
    ("/m/finance/books/{b}/projects/{id}", Method::PUT),
    // **WI 267 (F20.2 rez 2):** vydavky. Čítanie smie každý člen knihy
    // (404 `book_not_found` pre neclena — fail-closed), zápis len
    // Vlastník/Správca (403 `not_manager`). Schvaľovanie je write-cestou
    // (`expense_approve`), rozhodnutie je append-only a jedno per
    // schvaľovateľ. Handler je v dcérskom module `rest_expenses`.
    ("/m/finance/books/{b}/expenses", Method::GET),
    ("/m/finance/books/{b}/expenses", Method::POST),
    ("/m/finance/books/{b}/expenses/{id}", Method::GET),
    ("/m/finance/books/{b}/expenses/{id}", Method::PUT),
    ("/m/finance/books/{b}/expenses/{id}/approve", Method::POST),
    // **WI 532 (D-100, #6414 — návrh A):** bločky k výdavku — viazanie
    // blobu a trash. Práva stráži modul (`expense_attachments::gate`:
    // add = requester výdavku alebo manažér; remove po schválení len
    // manažér) — `REST_RIGHTS` je `Authenticated` ako ostatné finance dáta.
    // WI 551: GET = čítacia cesta príloh výdavku pre FE 533 (členstvo stráži
    // `require_member` v handleri; zápis stráži `expense_attachments::gate`).
    ("/m/finance/books/{b}/expenses/{id}/attachments", Method::GET),
    ("/m/finance/books/{b}/expenses/{id}/attachments", Method::POST),
    ("/m/finance/books/{b}/expenses/{id}/attachments/{a}", Method::DELETE),
    // **WI 276 (F20.4 rez 2):** prepojenie faktúr s platbami — list/create
    // záznamov nôh a unlink celého linku (DELETE = kôš, D-09). Zápisy sú
    // manage-op (owner|manager, 403 `not_manager`). Handler je v dcérskom
    // module `rest_payment_link`.
    ("/m/finance/books/{b}/payment-links", Method::GET),
    ("/m/finance/books/{b}/payment-links", Method::POST),
    ("/m/finance/books/{b}/payment-links/{id}", Method::DELETE),
    // **WI 278 (F20.2/F20.6):** nastavenie knihy v `fin_setting` — čítanie
    // celej uzavretej zásoby a zápis jedného kľúca operáciou
    // `book_setting_set`. **Aditívne:** existujúca ruta `…/settings`
    // (osem stĺpcov `fin_book`) sa nemení — sesterská cesta má iný objekt
    // a nemá verziu riadka, preto nepoužíva `expected_version`. Čítanie
    // je pre hocakú rolu člena, zápis pýta **existujúce** právo
    // `settings_update` (owner|manager, 403 `not_manager`); nečlen je pri
    // oboch 404 `book_not_found`. Handler je v dcérskom module
    // `rest_book_setting`.
    ("/m/finance/books/{b}/book-settings", Method::GET),
    ("/m/finance/books/{b}/book-settings", Method::PUT),
    // **WI 349 (F18k rez 2A):** REST dvere nad asset doménou — handler v
    // dcérskom module `rest_assets`. Doména, operácie aj brána sú z rezu 1;
    // toto **len pridáva dvere**: čítanie smie hocjaká rola člena, zápis
    // pýta Vlastníka/Správcu (403 `not_manager`, tá istá matica ako WS test
    // `wi349_brana_rol_not_manager`); nečlen je na všetkých piatich 404
    // `book_not_found`. `assets` je statický úsek (matchit 0.8), bezpečný
    // vedľa dynamických `{a}`/`{t}` — rovnaké péro ako `expenses`/`projects`.
    ("/m/finance/books/{b}/assets", Method::GET),
    ("/m/finance/books/{b}/assets", Method::POST),
    ("/m/finance/books/{b}/assets/{a}", Method::GET),
    ("/m/finance/books/{b}/assets/{a}", Method::PUT),
    ("/m/finance/books/{b}/assets/{a}", Method::DELETE),
    // **WI 496 (F18k):** obnova z koša — šiesta asset-cesta, aditívne.
    // `restore` je statický úsek vedľa dynamickej `{a}` (matchit 0.8 dáva
    // statickému prednosť, vzor `…/transactions/{t}/restore`).
    ("/m/finance/books/{b}/assets/{a}/restore", Method::POST),
    // **WI 350 (F18l MR b, čítanie):** štyri GET dvere nad investíciami —
    // handler v dcérskom module `rest_stocks`. Nečlen 404 `book_not_found`,
    // akcia mimo knihy 404 `stock_not_found`. `stocks` je statický úsek
    // (matchit 0.8), rovnaké péro ako `assets`.
    ("/m/finance/books/{b}/stocks", Method::GET),
    ("/m/finance/books/{b}/stocks/{s}", Method::GET),
    ("/m/finance/books/{b}/stocks/{s}/prices", Method::GET),
    ("/m/finance/books/{b}/stocks/{s}/trades", Method::GET),
    // **WI 350 (F18l MR b, zápis):** päť POST dverí nad investíciami —
    // `stock_create`, `stock_close`, `stock_reopen`, `trade_*`, `price_set`.
    // Žiadna vlastná append cesta: všetky idú cez `rest_accounts::submit`
    // (append + tvar + brána + aplikácia v **jednej** transakcii, D-35/D-37),
    // rolu rozhoduje `require_action` tou istou maticou ako WS (`role_allows`
    // :3046). `close`/`reopen` sú dve cesty, nie `PUT …/stocks/{s}`: sú to
    // dve rôzne operácie a telá nemajú čo patchovať.
    ("/m/finance/books/{b}/stocks", Method::POST),
    ("/m/finance/books/{b}/stocks/{s}/close", Method::POST),
    ("/m/finance/books/{b}/stocks/{s}/reopen", Method::POST),
    ("/m/finance/books/{b}/stocks/{s}/trades", Method::POST),
    ("/m/finance/books/{b}/stocks/{s}/prices", Method::POST),
];

// --- práva routov (MYHSN-131, D-39 už nie je interim) ----------------------

/// Deklarácia práv pre routy modulu — **rovnaká množica** ako [`ROUTES`],
/// trvá na tom `m131_route_table_and_declared_rights_match_exactly`.
///
/// * `ping` je `Public` rovnako ako u `hello`: číta iba statické konštanty
///   (verzie), žiadne dáta (health probe).
/// * Dátové cesty sú `Authenticated`: uzol overí reláciu, **vnútroknihové
///   role (5 rolí D-35) strážime v module** — `Perm(bit)` tu nie je, lebo
///   F14a bit nie je rola v knihe (pozri komentár k `hello::REST_RIGHTS`:
///   členstvo viazané na kanál je úloha F18, nie MYHSN-131).
/// * Parametrické cesty (`{b}`, `{acct}`) sa na request ceste reťazcovo
///   nezhodujú — `declared_right` vráti `None` a uzol dosadí východzie
///   `Authenticated` (fail-closed, D-36). Deklarácia teda nielen testuje
///   množicu routov, ale je aj zdokumentovaným východzím stavom.
pub const REST_RIGHTS: &[RestRightSpec] = &[
    RestRightSpec {
        path: "/m/finance/ping",
        method: "GET",
        right: RestRight::Public,
    },
    RestRightSpec {
        path: "/m/finance/books",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/settings",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/settings",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/members",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/members",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/members/{acct}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/owner-transfer",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **F18p (MYHSN-91):** záloha/obnova — dáta knihy, rolu strážime
    // v module; uzol overí len reláciu (zhodné s ostatnými dátovými cestami).
    RestRightSpec {
        path: "/m/finance/books/{b}/backup",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 353 (F18p slice 2):** run plánovanej zálohy — tá istá voľba ako
    // pri `backup`: uzol overí reláciu, rolu strážime v module
    // (`role_allows`, akcia `backup_run`).
    RestRightSpec {
        path: "/m/finance/books/{b}/backup/run",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/backup/{id}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/restore",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // F18c rez B: rovnaká voľba ako pri F18a — uzol overí reláciu,
    // vnútroknihové role strážime v module (`role_allows`), nie v práve routu.
    RestRightSpec {
        path: "/m/finance/books/{b}/accounts",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/accounts",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/accounts/{a}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/accounts/{a}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/accounts/{a}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/accounts/{a}/balance",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}/restore",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **F18i rez 2 (WI 60):** tá istá voľba ako pri transakciách — uzol
    // overí reláciu, **rozhoduje rola v knihe** (`require_action` v
    // handleri + matica rolí v `gate`). Množicu drží pod kontrolou
    // `m131_route_table_and_declared_rights_match_exactly`: bez tohto záznamu
    // by test spadol, aj keby routa v `ROUTES` bola.
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/reconcile",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 203:** zrovnanie s `ROUTES` — report (WI 65) aj dashboard (WI 64)
    // čítajú dáta knihy; rolu strážime v module, uzol overí reláciu.
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/report",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/dashboard",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // WI 90: prevod — reláciu overí uzol, **role v oboch knihách** rozhoduje
    // modul (matica rolí, dvakrát), preto `Authenticated` ako pri transakciách.
    RestRightSpec {
        path: "/m/finance/books/{b}/transfers",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // F18e rez 3: rovnaka uroven — relaciu overi uzol, rola knih v module
    RestRightSpec {
        path: "/m/finance/books/{b}/tags",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/tags",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/tags/{t}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/tags/{t}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/tags/{t}/merge",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}/tags",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}/tags/{g}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // F18e rez 1 (WI 124): príjemcovia. Rovnaká úroveň ako štítky — reláciu
    // overí uzol, **rolu knihy** rozhoduje modul (matica rolí), preto
    // `Authenticated` a nie `Perm(bit)`.
    RestRightSpec {
        path: "/m/finance/books/{b}/payees",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/payees",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 569 (MYHSN-102):** rules — rolu strážime v module (`payee_rules::gate`),
    // uzol overí len reláciu (zhodné s ostatnými dátovými cestami).
    RestRightSpec {
        path: "/m/finance/books/{b}/rules",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/rules",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/rules/{r}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/rules/{r}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/payees/{p}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/payees/{p}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // **WI 339 (F18e rez 4):** `payee_merge`. Rovnaká úroveň ako zvyšné
    // payee routy — `Authenticated`, nie `Perm(bit)`: reláciu overí uzol,
    // **rolu knihy** rozhoduje modul (`role_allows` → owner|manager), a
    // práve preto je matica rolí na jedinom mieste. Zdieľať bit tu by
    // znamenalo druhú pravdu o tom, kto smie zlúčiť.
    RestRightSpec {
        path: "/m/finance/books/{b}/payees/{p}/merge",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // F18e rez 1 (WI 56): vzory (hľadaná operácia) a kategórie — rovnaká
    // úroveň: reláciu overí uzol, rolu knihy rozhoduje modul.
    RestRightSpec {
        path: "/m/finance/books/{b}/payees/search",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/categories",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/categories",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/categories/{c}/move",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/categories/{c}/aggregate",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 168 (MYHSN-80):** premenovanie — tá istá voľba ako pri zvyšných
    // kategóriách: uzol overí reláciu volajúceho s knižnicou, **rozhoduje
    // rola v knihe** (`require_action` v handleri + matica rolí v
    // `role_allows`). Bez tohto záznamu spadne `m131_route_table_and_declared_rights_match_exactly`
    // — ten test je dôvod, prečo sa routa nedá pridať bez práva.
    RestRightSpec {
        path: "/m/finance/books/{b}/categories/{c}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    // **WI 125 (F18e rez 2):** koš kategórie — tá istá voľba ako PUT
    // (reláciu overí uzol, rolu rozhoduje modul). Bez tohto záznamu
    // spadne `m131_route_table_and_declared_rights_match_exactly`.
    RestRightSpec {
        path: "/m/finance/books/{b}/categories/{c}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // **WI 215:** obnova kategórie z koša — tá istá voľba ako DELETE
    // vyššie (reláciu overí uzol, **rolu rozhoduje modul**: handler volá
    // `require_action(…, "category_trash")`, teda obnovuje len Vlastník/
    // Správca, ostatní 403 `not_manager`). Bez tohto záznamu spadne
    // `m131_route_table_and_declared_rights_match_exactly` aj
    // `wi203_router_and_routes_table_match_exactly_finance`.
    RestRightSpec {
        path: "/m/finance/books/{b}/categories/{c}/restore",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **F18j rez 3 (WI 61):** čítací pohľad rozpočtov — tá istá úroveň:
    // uzol overí reláciu, **členstvo v knihe** rozhoduje modul
    // (`require_member` v handleri; číta každá rola, neverejník 404).
    RestRightSpec {
        path: "/m/finance/books/{b}/budgets",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 336:** zápis rozpočtov — tá istá voľba ako pri ostatných dátových
    // cestách: uzol overí reláciu volajúceho s knižnicou, **rolu rozhoduje
    // modul** (`require_manager` v handleri + matica `role_allows` pre
    // `budget_set`/`budget_delete`, D-37). Bez týchto záznamov padne
    // `m131_route_table_and_declared_rights_match_exactly` aj
    // `wi203_router_and_routes_table_match_exactly_finance`.
    RestRightSpec {
        path: "/m/finance/books/{b}/budgets",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/budgets/{id}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // F18f rez 1 (MYHSN-81): vlastné polia. Rovnaká úroveň ako štítky —
    // reláciu overí uzol, **rolu knihy** rozhoduje modul (matica rolí),
    // preto `Authenticated` a nie `Perm(bit)`: F14a bit nie je rola v knihe.
    RestRightSpec {
        path: "/m/finance/books/{b}/fields",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/fields",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/fields/{f}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/fields/{f}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/field-values",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/fields/{f}/values",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/fields/{f}/values",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // F18h rez 3 (WI 59): čítacia cesta plánov + spúšť scheduleru.
    // `Authenticated` rovnako ako ostatné dátové cesty — vnútroknihové
    // role strážime v module (`require_member`, `require_manager`).
    // **WI 337:** zápisové cesty (PUT kolekciový `plan_create`, DELETE
    // item `plan_delete`) majú ten istý stupeň — uzol overí reláciu,
    // rolu (owner/manager) a nečlena 404/403 strážime v module cez
    // `require_manager` (D-36 fail-closed, D-37 zhoda s WS bránou).
    RestRightSpec {
        path: "/m/finance/books/{b}/plans",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/plans",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/plans/{id}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/plans/run",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 344 (F20.7 G2b):** rovnaká úroveň ako ostatné dátové cesty —
    // reláciu overí uzol, členstvo (404 `book_not_found`) a rolu
    // (403 `not_manager`) strážime v module cez `require_member` /
    // `require_manager` (D-36 fail-closed, D-37 zhoda s WS bránou).
    RestRightSpec {
        path: "/m/finance/books/{b}/reminders",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/reminders/run",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 536 (D-100 OK #6507):** upomienky schvaľovania — presne rovnaká
    // úroveň ako `reminders/run`: reláciu overí uzol, členstvo (404
    // `book_not_found`) a rolu (403 `not_manager`, matica `expense_reminders_run`)
    // strážime v module (D-36 fail-closed, D-37 zhoda s WS bránou).
    RestRightSpec {
        path: "/m/finance/books/{b}/expense-reminders/run",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 351:** uložené filtre — tá istá voľba ako susedné
    // `transactions/report` (WI 65) a `categories` (WI 56): uzol overí
    // reláciu volajúceho s knižnicou, **členstvo a rolu rozhoduje modul**
    // (`require_member` pri čítaní → 404 `book_not_found`; zápis/mazanie na
    // riadku matice `txn_create` → 403 `not_member` pre Čitateľa, D-37).
    // Bez týchto záznamov padnú `m131_route_table_and_declared_rights_match_exactly`
    // aj `wi203_router_and_routes_table_match_exactly_finance`.
    RestRightSpec {
        path: "/m/finance/books/{b}/saved-filters",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/saved-filters",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/saved-filters/{filter_id}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/saved-filters/{filter_id}/use",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // F18g rez 1 (WI 58): práva rovnaké ako ostatné dátové cesty —
    // reláciu overí uzol, členstvo a rolu modul (`require_member`,
    // matica rolí: príloha = obsah transakcie).
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}/attachments",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/{t}/attachments",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/attachments",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/attachments/{a}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // **WI 101 (D-82, rez 1):** kanál príloh. Deklarácia `Authenticated`
    // drží 401 bez relácie; **role (owner|manager) rozhoduje handler**
    // (`require_manager` s akciami `attachments_*` v matici rolí) —
    // rovnaký vzor ako dátové cesty modulu vyššie. Hex restore kanál je
    // právo zakladať (hociktorý aktívny účet, B1 vzor F18p).
    RestRightSpec {
        path: "/m/finance/books/{b}/attachments/backup",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/attachments/backup/{id}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/attachments/restore",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // F18b rez 2 (WI 136): referenčné cesty. GET cesty zostávajú
    // `Authenticated` — tabuľky neobsahujú súkromné dáta (kódy/názvy/škály,
    // verejné ECB kurzy). **POST /m/finance/rates/ecb** je od review MR !70
    // admin-gated **v handleri** (`require_admin` pri `caller` nižšie —
    // rovnaký vzor ako uzlové `/admin/*` routes, `api::require_admin`,
    // api.rs:1878): globálne kurzy píšu do jednej tabuľky pre všetky
    // knihy/tenanty. Deklarácia `Authenticated` drží 401 bez relácie,
    // 403 `admin_required` rozhoduje handler — stráž m131 (rovnosť množín
    // `(path, method)`) tým nie je dotknutá.
    RestRightSpec {
        path: "/m/finance/currencies",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/rates",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/rates/ecb",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 203 / WI 66:** zrovnanie s `ROUTES` — report builder (WI 66)
    // číta dáta knihy; roly strážime v module, uzol overí reláciu.
    RestRightSpec {
        path: "/m/finance/books/{b}/transactions/report/build",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 251:** náhľad importu. `Authenticated` je tá istá abeceda ako
    // pri všetkých dátových cestách modulu — uzol overí reláciu,
    // **vnútroknihovú rolu stráži modul** (`require_manager`, akcia
    // `import_preview` = Vlastník + Správca; nečlen 404 `book_not_found`,
    // member/reader 403 `not_manager`).
    RestRightSpec {
        path: "/m/finance/books/{b}/import/preview",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 255:** commit importu — tá istá abeceda ako preview/export:
    // uzol overí reláciu, vnútroknihovú rolu stráži modul
    // (`require_manager`, akcia `import_commit` = Vlastník + Správca;
    // nečlen 404 `book_not_found`, member/reader 403 `not_manager`).
    RestRightSpec {
        path: "/m/finance/books/{b}/import/commit",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 300 (G5e, #3809):** vrátenie dávky — tá istá abeceda ako
    // commit/preview: uzol overí reláciu, vnútroknihovú rolu stráži modul
    // (`require_manager`, akcia `import_undo` = Vlastník + Správca; nečlen
    // 404 `book_not_found`, member/reader 403 `not_manager`).
    RestRightSpec {
        path: "/m/finance/books/{b}/import/undo",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 567 (MYHSN-101, bod 1):** report zhody per dávka + export —
    // tá istá abeceda ako commit/undo: uzol overí reláciu, vnútroknihovú
    // rolu stráži modul (`require_manager`, akcia `import_report` =
    // Vlastník + Správca; nečlen 404 `book_not_found`, member/reader 403
    // `not_manager`). Report vydáva per-dávku obsah importu — rovnaká
    // dôveryhosť ako náhľad/export, preto nie je to bežné čítanie.
    RestRightSpec {
        path: "/m/finance/books/{b}/import/report/{batch_id}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 555 (F21-B):** konverzia doplnkom — tá istá abeceda ako
    // preview/commit/undo: uzol overí reláciu, vnútroknihovú rolu stráži
    // modul (`require_manager`, akcia `plugin_convert` = Vlastník +
    // Správca; nečlen 404 `book_not_found`, member/reader 403
    // `not_manager`).
    RestRightSpec {
        path: "/m/finance/books/{b}/import/convert",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 252:** export knihy — `Authenticated` je tá istá voľba ako pri
    // všetkých dátových cestách modulu (uzol overí reláciu, vnútroknihovú
    // rolu stráži matica: `export` = owner + Správca, teda `not_manager`
    // pre accountant/member/reader). `Perm(bit)` tu nie je — F14a bit nie
    // je rola v knihe.
    RestRightSpec {
        path: "/m/finance/books/{b}/export",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 534:** mesačný balík pre účtovníka — **rovnaké dvere ako
    // `/export`**: `Authenticated` je tá istá voľba ako pri všetkých
    // dátových cestách modulu (uzol overí reláciu, vnútroknihovú rolu
    // stráži modul: `export` = owner + Správca, teda `not_manager` pre
    // accountant/member/reader; nečlen 404 `book_not_found`).
    RestRightSpec {
        path: "/m/finance/books/{b}/export/accountant-package",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 262 (F20.1 rez 1):** faktúry — štyri cesty. `Authenticated` je
    // tá istá abeceda ako pri všetkých dátových cestách modulu: uzol
    // overí reláciu, **vnútroknihovú rolu stráži modul** (`require_action`
    // → matica `role_allows`: čítanie smie aj Čitateľ, zápis len
    // Vlastnik/Spravca/Účtovník; nečlen 404 `book_not_found`,
    // member/reader 403 `not_member`).
    RestRightSpec {
        path: "/m/finance/books/{b}/invoices",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/invoices",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/invoices/{id}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/invoices/{id}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    // **WI 340:** PDF — tá istá dvere ako detail; rolu stráži handler (D-37).
    RestRightSpec { path: "/m/finance/books/{b}/invoices/{id}/pdf", method: "GET", right: RestRight::Authenticated },
    // **WI 530:** aging — tá istá dvere ako čítanie faktúr (`require_member`
    // v handleri: aj Čitateľ, nečlen 404 `book_not_found`); uzol overí
    // reláciu, rolu v knihe stráži modul (D-37).
    RestRightSpec { path: "/m/finance/books/{b}/invoices/aging", method: "GET", right: RestRight::Authenticated },
    // **WI 265 (F20.3):** projekty — štyri cesty. `Authenticated` je tá
    // istá abeceda ako pri všetkých dátových cestách modulu: uzol overí
    // reláciu, **vnútroknihovú rolu stráži modul** (`require_action` →
    // matica `role_allows`: čítanie smie aj Čitateľ, zápis len
    // Vlastnik/Spravca/Účtovník; nečlen 404, ostatní 403 `not_member`).
    RestRightSpec {
        path: "/m/finance/books/{b}/projects",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/projects",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/projects/{id}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/projects/{id}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    // **WI 267 (F20.2 rez 2):** vydavky — tá istá abeceda: uzol overí
    // reláciu, vnútroknihovú rolu stráži modul (`require_action` →
    // nečlen 404 `book_not_found`, member/reader/accountant 403
    // `not_manager`; čítanie smie každý člen).
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses/{id}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses/{id}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses/{id}/approve",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 532 (D-100 #6414):** bločky k výdavku — rovnaká konvencia ako
    // ostatné dátové cesty: reláciu overí uzol, členstvo a rolu strážim
    // v module (`expense_attachments::gate`; add = requester/manažér,
    // remove po schválení len manažér — D-37).
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses/{id}/attachments",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses/{id}/attachments",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/expenses/{id}/attachments/{a}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // **WI 276 (F20.4 rez 2):** práva routov prepojenia — rovnaký stupeň
    // ako zvyšok čítaní/zápisov knihy (členstvo a rola rozhodujú v handleri,
    // D-39 už nie je interim).
    RestRightSpec {
        path: "/m/finance/books/{b}/payment-links",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/payment-links",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/payment-links/{id}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // **WI 278 (F20.2/F20.6):** práva routov nastavenia knihy — rovnaký
    // stupeň ako zvyšok čítaní/zápisov knihy (členstvo rozhoduje
    // `require_member` → 404 `book_not_found`, rola `require_manager` →
    // 403 `not_manager`; obe v handleri, D-39 už nie je interim).
    RestRightSpec {
        path: "/m/finance/books/{b}/book-settings",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/book-settings",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    // **WI 349 (F18k rez 2A):** majetky — päť dverí `Authenticated`;
    // členstvo a rolu rozhoduje handler (`require_member` → 404
    // `book_not_found`, `require_action` → 403 `not_manager`), D-39 už
    // nie je interim — rovnaké declaring ako pri book-settings.
    RestRightSpec {
        path: "/m/finance/books/{b}/assets",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/assets",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/assets/{a}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/assets/{a}",
        method: "PUT",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/assets/{a}",
        method: "DELETE",
        right: RestRight::Authenticated,
    },
    // **WI 496:** obnova z koša — rovnaký stupeň ako zvyšok asset-ciest:
    // uzol overí reláciu, knižnú rolu rozhoduje handler (`require_action`
    // → 403 `not_manager`, nečlen 404 `book_not_found`).
    RestRightSpec {
        path: "/m/finance/books/{b}/assets/{a}/restore",
        method: "POST",
        right: RestRight::Authenticated,
    },
    // **WI 350 (F18l MR b, čítanie):** štyri investičné GET — rovnaký
    // stupeň ako zvyšok čítaní modulu: uzol overí reláciu, členstvo
    // rozhoduje handler (`require_member` → 404 `book_not_found`),
    // rola pri čítaní nerozhoduje (aj Čitateľ; matica WI 350 má
    // investičné hladiny len na zápisoch).
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}/prices",
        method: "GET",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}/trades",
        method: "GET",
        right: RestRight::Authenticated,
    },
    // **WI 350 (F18l MR b, zápis):** päť investičných POST — rovnaký
    // stupeň ako ostatné zápisy modulu (`assets`, `transactions`): uzol
    // overí reláciu, **knižnú rolu rozhoduje handler** (`require_action`
    // → 403 `not_manager`/`not_member`, nečlen 404 `book_not_found`).
    // `Perm(bit)` tu nie je — F14a bit nie je rola v knihe (D-39).
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}/close",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}/reopen",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}/trades",
        method: "POST",
        right: RestRight::Authenticated,
    },
    RestRightSpec {
        path: "/m/finance/books/{b}/stocks/{s}/prices",
        method: "POST",
        right: RestRight::Authenticated,
    },
];

pub fn router() -> Router<ModuleRouterState> {
    Router::new()
        .route("/m/finance/ping", get(ping))
        .route("/m/finance/books", get(list_books).post(create_book))
        .route("/m/finance/books/{b}", get(get_book))
        .route(
            "/m/finance/books/{b}/settings",
            get(get_settings).put(update_settings),
        )
        .route(
            "/m/finance/books/{b}/members",
            get(list_members).post(add_member),
        )
        .route("/m/finance/books/{b}/members/{acct}", delete(remove_member))
        .route("/m/finance/books/{b}/owner-transfer", post(transfer_owner))
        // F18p: backup/restore routy (handler v `finance_backup`)
        .merge(super::finance_backup::router())
        // WI 101 (D-82, rez 1): samostatný kanál príloh (handler v
        // `finance_att_backup`) — finbak archív sa nemení, prílohy idú
        // vlastnou cestou pod `/m/finance/books/{b}/attachments/*`.
        .merge(super::finance_att_backup::router())
        // F18c rez B (MYHSN-78) — handlers v dcérskom module
        .route(
            "/m/finance/books/{b}/accounts",
            get(rest_accounts::list_accounts).post(rest_accounts::create_account),
        )
        .route(
            "/m/finance/books/{b}/accounts/{a}",
            get(rest_accounts::get_account)
                .put(rest_accounts::update_account)
                .delete(rest_accounts::trash_account),
        )
        .route(
            "/m/finance/books/{b}/accounts/{a}/balance",
            get(rest_accounts::get_balance),
        )
        .route(
            "/m/finance/books/{b}/transactions",
            get(rest_accounts::list_transactions).post(rest_accounts::create_txn),
        )
        .route(
            "/m/finance/books/{b}/transactions/{t}",
            get(rest_accounts::get_txn)
                .put(rest_accounts::update_txn)
                .delete(rest_accounts::delete_txn),
        )
        .route(
            "/m/finance/books/{b}/transactions/{t}/restore",
            post(rest_accounts::restore_txn),
        )
        // **F18i rez 2 (WI 60):** hromadné odsúhlasenie RESTom. Susedstvo s
        // `/transactions/{t}` je zámerne — matchit uprednostní statický
        // segment `reconcile` pred parametrom `{t}` a metódy sa zvierajú na
        // rôznych vetvách, takže kolízia nenastane (overuje to test
        // `f18i_rez2_*`, nie len m131).
        .route(
            "/m/finance/books/{b}/transactions/reconcile",
            post(rest_accounts::reconcile_txn),
        )
        // **WI 65 (F18n rezu 2):** agregácia nad tou istou projekciou a
        // rovnakými predikátmi ako zoznam. Susedstvo s `/transactions/{t}`
        // je zámerne — matchit uprednostní statický segment `report` pred
        // parametrom `{t}` (rovnaké zvieranie, aké overuje `reconcile`
        // vyššie), kolízia nenastane.
        .route(
            "/m/finance/books/{b}/transactions/report",
            get(rest_accounts::report_transactions),
        )
        // **WI 66 (F18o):** report builder — vrstva nad reportom WI 65,
        // nie paralelný svet. Statický segment `report/build` pod tou
        // istou vetvou ako `report`: matchit už na `report` uprednostní
        // statickú vetvu pred `{t}` (overuje `reconcile`/`report` vyššie),
        // `build` je pod ňou ďalší statický segment — kolízia nenastane.
        // POZ: routa zámerne **nie je** v `ROUTES`/`REST_RIGHTS` —
        // chýbajú tam aj routy reportu (WI 65) a dashboardu (WI 64) a
        // dopĺňa ich M2 (D-120), nie autor rezu.
        .route(
            "/m/finance/books/{b}/transactions/report/build",
            get(rest_report_builder::report_build),
        )
        // **WI 64 (F18m rez 1):** dashboard = agregácie nad projekciami.
        // Statický segment `dashboard` na tejto hĺbke s ničím nekonkuruje
        // (žiadna parameter-vetva tu nie je), kolízia nenastane.
        .route(
            "/m/finance/books/{b}/dashboard",
            get(rest_dashboard::dashboard),
        )
        // WI 90: cross-book prevod (zdrojová kniha = {b}, cieľ v tele)
        .route(
            "/m/finance/books/{b}/transfers",
            post(rest_accounts::create_transfer),
        )
        .route(
            "/m/finance/books/{b}/tags",
            get(rest_tags::list_tags).post(rest_tags::create_tag),
        )
        .route(
            "/m/finance/books/{b}/tags/{t}",
            put(rest_tags::update_tag).delete(rest_tags::delete_tag),
        )
        .route("/m/finance/books/{b}/tags/{t}/merge", post(rest_tags::merge_tag))
        .route(
            "/m/finance/books/{b}/transactions/{t}/tags",
            post(rest_tags::attach_tag),
        )
        .route(
            "/m/finance/books/{b}/transactions/{t}/tags/{g}",
            delete(rest_tags::detach_tag),
        )
        // F18e rez 1 (WI 124): príjemcovia
        .route(
            "/m/finance/books/{b}/payees",
            get(rest_payees::list_payees).post(rest_payees::create_payee),
        )
        .route(
            "/m/finance/books/{b}/payees/{p}",
            put(rest_payees::update_payee).delete(rest_payees::trash_payee),
        )
        // **WI 569 (MYHSN-102):** učiace sa rules — CRUD pod knihou
        .route(
            "/m/finance/books/{b}/rules",
            get(rest_payee_rules::list_rules).post(rest_payee_rules::create_rule),
        )
        .route(
            "/m/finance/books/{b}/rules/{r}",
            put(rest_payee_rules::update_rule).delete(rest_payee_rules::delete_rule),
        )
        // **WI 339 (F18e rez 4):** zlúčenie príjemcu. `{p}` = zdroj.
        .route(
            "/m/finance/books/{b}/payees/{p}/merge",
            post(rest_payees::merge_payee),
        )
        // F18e rez 1 (WI 56): vzory príjemcov = hľadaná operácia (čítanie
        // ledgera s keyset stránkovaním), žiadna entita vzoru.
        .route(
            "/m/finance/books/{b}/payees/search",
            get(rest_payees::search_payees),
        )
        // F18e rez 1 (WI 56): vnorené kategórie — strom s materializovanou
        // cestou; agregácia podstromu jedným indexovým dotazom.
        .route(
            "/m/finance/books/{b}/categories",
            get(rest_categories::list_categories).post(rest_categories::create_category),
        )
        .route(
            "/m/finance/books/{b}/categories/{c}/move",
            post(rest_categories::move_category),
        )
        .route(
            "/m/finance/books/{b}/categories/{c}/aggregate",
            get(rest_categories::aggregate_category),
        )
        // **WI 168 (MYHSN-80):** premenovanie kategórie (MYHSN-80, FE WI 164
        // na to čakalo). matchit: `/categories/{c}` (PUT) je iná vetva než
        // `/categories/{c}/move` (POST) — segmenty sa líšia počtom, kolízia
        // nenastáva; istotu drží test `m131_route_table_and_declared_rights_match_exactly`
        // a REST test na 404/405.
        .route(
            "/m/finance/books/{b}/categories/{c}",
            put(rest_categories::rename_category).delete(rest_categories::trash_category),
        )
        // **WI 215:** obnova kategórie z koša — `POST …/restore` posiela
        // invertovanú `category_trash` (`trashed_on: null`, D-09). Rovnaký
        // vzor ako `POST …/transactions/{t}/restore` vyššie (WI precedens
        // `restore_txn`). Statický segment `restore` je samostatná vetva
        // matchitu vedľa `move`/`aggregate`.
        .route(
            "/m/finance/books/{b}/categories/{c}/restore",
            post(rest_categories::restore_category),
        )
        // **F18j rez 3 (MYHSN-85 / WI 61):** čítací pohľad na rozpočty —
        // sken logu `fin:<book_id>` (`budgets::current_budgets`), keyset
        // quadrupliou `(year, month, category_id, budget_id)`, strop
        // stránky. **Aditívne:** žiadna existujúca cesta sa nemení;
        // statický segment `budgets` sa nezaviera s `{c}`-routami (počet
        // segmentov rozhoduje, matchit sa stretáva na inej vetve).
        // **WI 336:** aditívny `.put` na tej istej kolekcii (telo nesie
        // `budget_id` — upsert kľúč operácie, pozri `rest_budgets`) a nová
        // item cesta `DELETE …/budgets/{id}` (payload `budget_delete` je práve
        // `{budget_id}`). matchit: `/budgets` (GET+PUT) a `/budgets/{id}`
        // (DELETE) majú rôzny počet segmentov — kolízia nenastáva, rovnaký
        // vzor ako `/payees` vs `/payees/{p}`.
        .route(
            "/m/finance/books/{b}/budgets",
            get(rest_budgets::list_budgets).put(rest_budgets::put_budget),
        )
        .route(
            "/m/finance/books/{b}/budgets/{id}",
            delete(rest_budgets::delete_budget),
        )
        // F18f rez 1 (MYHSN-81): vlastné polia
        .route(
            "/m/finance/books/{b}/fields",
            get(rest_fields::list_fields).post(rest_fields::create_field),
        )
        .route(
            "/m/finance/books/{b}/fields/{f}",
            put(rest_fields::update_field).delete(rest_fields::delete_field),
        )
        .route(
            "/m/finance/books/{b}/field-values",
            get(rest_fields::list_field_values),
        )
        // F18h rez 3 (WI 59): čítacia cesta plánov (sken logu, row-value
        // keyset `(created_seq, plan_id)`, strop + `has_more`) a spúšť
        // scheduleru (`POST …/plans/run`, idempotentné; žiadny časovač
        // v procese — volá ho operátor z cronu). **Aditívne.**
        // **WI 337:** `PUT …/plans` = `plan_create` (kľúč `plan_id` nesie
        // telo, uzol ho negeneruje), `DELETE …/plans/{id}` = `plan_delete`
        // (payload je práve `{plan_id}`). Statický úsek `run` stojí vedľa
        // dynamickej `{id}` — matchit 0.8 dáva statickému prednosť a
        // metódy sa nelíšia (rovnaký vzor ako `payees/{p}` vedľa
        // `payees/search`). Spúšťanie plánov zostáva len na `run` (WI 176).
        .route(
            "/m/finance/books/{b}/plans",
            get(rest_plans::list_plans).put(rest_plans::put_plan),
        )
        .route(
            "/m/finance/books/{b}/plans/{id}",
            delete(rest_plans::delete_plan),
        )
        .route(
            "/m/finance/books/{b}/plans/run",
            post(rest_plans::run_plans),
        )
        // **WI 344 (F20.7 G2b, D-178):** vstupeň upomienok. `run` je beh
        // nad celou knihou pre referenčný deň (cron operátora, žiadny
        // časovač v procese — ten istý vzor ako `plans/run`), `GET` je
        // čítanie `fin_reminder_log` pre FE schránku. Statický úsek `run`
        // vedľa kolekciovej GET routy — ten istý vzor ako `plans` /
        // `plans/run`. **Aditívne.**
        .route(
            "/m/finance/books/{b}/reminders",
            get(rest_reminders::list_reminders),
        )
        .route(
            "/m/finance/books/{b}/reminders/run",
            post(rest_reminders::run_reminders),
        )
        // **WI 536 (D-100 OK #6507):** vstupeň upomienok schvaľovania —
        // `POST …/expense-reminders/run` je beh nad čakajúcimi výdavkami pre
        // referenčný deň (cron operátora, žiadny časovač v procese — ten istý
        // vzor ako `reminders/run` / `plans/run`). Samostatná trasa: fakturačný
        // beh ostáva bez zmeny. **Aditívne.**
        .route(
            "/m/finance/books/{b}/expense-reminders/run",
            post(rest_expense_reminders::run_expense_reminders),
        )
        // F18g rez 1 (MYHSN-82 / WI 58): prílohy transakcií. **Aditívne**
        // — žiadna existujúca route sa nemení. Binárny obsah sa naďalej
        // nahráva existujúcim `POST /media` (media vrstva); tieto cesty
        // len viažu/odväzujú (trash) a vypisujú projekciu.
        .route(
            "/m/finance/books/{b}/transactions/{t}/attachments",
            get(rest_attachments::list_attachments_for_tx)
                .post(rest_attachments::add_attachment),
        )
        .route(
            "/m/finance/books/{b}/attachments",
            get(rest_attachments::list_attachments),
        )
        .route(
            "/m/finance/books/{b}/attachments/{a}",
            delete(rest_attachments::remove_attachment),
        )
        .route(
            "/m/finance/books/{b}/fields/{f}/values",
            put(rest_fields::set_field_value).delete(rest_fields::clear_field_value),
        )
        // F18b rez 2 (WI 136): meny a kurzy — globálne referenčné cesty
        // (handlers v dcérskom module `currencies`).
        .route("/m/finance/currencies", get(currencies::list_currencies))
        .route("/m/finance/rates", get(currencies::list_rates))
        // WI 152 (nita review !70): ECB routa má vlastný strop tela
        // (`currencies::ECB_BODY_LIMIT_BYTES`, 256 KiB — odôvodnenie pri
        // konštante). Cez `crate::api::route_body_limit`, NIE surové
        // `DefaultBodyLimit::max` — iba táto vrstva prepíše
        // `BodyLimitReport`, takže 413 ide existujúcou obálkou
        // `payload_too_large` s `limit_bytes` tohto stropu (vzor
        // restore routa, `finance_backup.rs:599-604`). Ostatné routy
        // ostávajú na globálnom strope (`api::GLOBAL_BODY_LIMIT_BYTES`).
        .route(
            "/m/finance/rates/ecb",
            post(currencies::import_ecb).layer(axum::middleware::from_fn_with_state(
                currencies::ECB_BODY_LIMIT_BYTES,
                crate::api::route_body_limit,
            )),
        )
        // **WI 251 (F19):** náhľad importu (handler v dcérskom module
        // `finance_import_preview`). Routa má vlastný strop tela
        // (`finance_import_preview::IMPORT_TRANSPORT_LIMIT_BYTES`, 33 MiB)
        // — globálny `GLOBAL_BODY_LIMIT_BYTES` (2 MiB) sa **nezvyšuje**;
        // rovnaký mechanizmus ako ECB a restore routa, teda
        // `crate::api::route_body_limit`, nie surové `DefaultBodyLimit::max`.
        // Náhľad **nezapisuje** do úložne ani do knihy.
        .merge(super::finance_import_preview::router())
        // **WI 255 (F19d):** commit importu — router dcérskeho modulu
        // `finance_import_commit` (tenká brána nad `mmex_import::import_mmb`).
        // Routa má ten istý transportný strop ako preview
        // (`IMPORT_TRANSPORT_LIMIT_BYTES` cez `route_body_limit`);
        // globálny `GLOBAL_BODY_LIMIT_BYTES` sa **nezvyšuje**.
        .merge(super::finance_import_commit::router())
        // **WI 555 (F21-B):** konverzia doplnkom — router dcérskeho modulu
        // `finance_plugin_convert` (`POST .../import/convert` + zdieľaný
        // parser `converted_ref` obálky pre preview/commit). Routa má
        // vlastný transportný strop (`CONVERT_TRANSPORT_LIMIT_BYTES` —
        // hex zdvojnásobí veľkosť súboru); globálny strop sa nezvyšuje.
        .merge(super::finance_plugin_convert::router())
        // **WI 300 (G5e, #3809):** vrátenie importnej dávky — router
        // dcérskeho modulu `finance_import_undo` (tenká brána nad
        // `mmex_import::undo_import`). Telo je len `{batch_id}` (UUID),
        // globálny strop `GLOBAL_BODY_LIMIT_BYTES` stačí — žiadny
        // transportný strop routy netreba (na rozdiel od commitu s .mmb).
        .merge(super::finance_import_undo::router())
        // **WI 567 (MYHSN-101, bod 1):** report zhody importnej dávky +
        // export — router dcérskeho modulu `finance_import_report` (tenká
        // brána nad `mmex_import::import_report`). GET bez tela — žiadny
        // transportný strop routy netreba (na rozdiel od commitu/preview,
        // ktoré telom nesú súbor).
        .merge(super::finance_import_report::router())
        // **WI 252:** export knihy — router dcérskeho modulu
        // `finance_book_export` (handler + čítacia vrstva nad existujúcimi
        // exportérmi). Rovnaký vzor ako dcérske routy vyššie: routa patrí
        // do tohto routeru, brána `module_gate` ju kryje rovnako.
        .merge(super::finance_book_export::router())
        // **WI 534:** mesačný balík pre účtovníka — router dcérskeho
        // modulu `finance_export_package` (ZIP nad tými istými editormi,
        // bajtovo identický s priamym exportom). Rovnaký vzor ako merge
        // vyššie: routa patrí do routeru modulu `finance`, brána
        // `module_gate` ju kryje rovnako.
        .merge(super::finance_export_package::router())
        // **WI 262 (F20.1 rez 1):** faktúry — handlers v dcérskom module
        // `rest_invoices`. **Aditívne:** žiadna existujúca cesta sa nemení.
        // `invoices` je statický úsek vedľa dynamickej `{t}`/`{a}` rovnako
        // ako `transactions/reconcile` či `attachments/backup` — matchit
        // 0.8 dáva statickému prednosť, kolízia nenastáva (stráž
        // `m131_route_table_and_declared_rights_match_exactly`).
        // Zápis má **vlastný strop tela** `MAX_OP_BYTES` (64 KiB, tá
        // istá konštanta ako strop `fin.op` v `validate_op`): telo nad
        // ním sa nemôže stať platnou operáciou, a `route_body_limit`
        // (NIE surové `DefaultBodyLimit::max`) prepíše `BodyLimitReport`,
        // takže 413 hlási `limit_bytes` tohto stropu — vzor ECB/restore.
        // Globálny `GLOBAL_BODY_LIMIT_BYTES` sa **nezvyšuje**.
        .route(
            "/m/finance/books/{b}/invoices",
            get(rest_invoices::list_invoices)
                .post(rest_invoices::create_invoice)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/invoices/{id}",
            get(rest_invoices::get_invoice)
                .put(rest_invoices::update_invoice)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 340:** PDF — GET bez tela, strop tela nepotrebuje (vzor export).
        .route("/m/finance/books/{b}/invoices/{id}/pdf", get(rest_invoices::get_invoice_pdf))
        // **WI 530:** aging faktúr — GET bez tela, strop tela nepotrebuje
        // (vzor PDF/export). Statický úsek `aging` na mieste dynamickej
        // `{id}`: matchit 0.8 dáva statickému prednosť, kolízia nenastáva
        // (rovnaký vzor ako `/books/restore` vedľa `/books/{b}`); stráž
        // `wi203_router_and_routes_table_match_exactly_finance` extrahuje
        // routy priamo z tohto `router()`, preto záznam sem a nie do
        // merge dcérskeho modulu.
        .route("/m/finance/books/{b}/invoices/aging", get(rest_invoice_aging::invoice_aging))
        // **WI 265 (F20.3):** projekty a nákladové strediská — handler v
        // dcérskom module `rest_projects`. **Aditívne:** žiadna existujúca
        // cesta sa nemení. Zápis má vlastný strop tela `MAX_OP_BYTES`
        // (rovnaký vzor ako faktúry — `route_body_limit`, nie surové
        // `DefaultBodyLimit::max`; globálny strop sa nezvyšuje).
        .route(
            "/m/finance/books/{b}/projects",
            get(rest_projects::list_projects)
                .post(rest_projects::create_project)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/projects/{id}",
            get(rest_projects::get_project)
                .put(rest_projects::update_project)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 267 (F20.2 rez 2):** vydavky — handlers v dcérskom module
        // `rest_expenses`. **Aditívne:** žiadna existujúca cesta sa nemení;
        // `expenses` je statický úsek vedľa dynamickej `{t}`/`{a}` (matchit
        // 0.8 dáva statickému prednosť). Rovnaký strop tela `MAX_OP_BYTES`
        // ako faktúry — telo nad ním sa nemôže stať platnou operáciou.
        .route(
            "/m/finance/books/{b}/expenses",
            get(rest_expenses::list_expenses)
                .post(rest_expenses::create_expense)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/expenses/{id}",
            get(rest_expenses::get_expense)
                .put(rest_expenses::update_expense)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/expenses/{id}/approve",
            post(rest_expenses::approve_expense)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 532 (D-100 #6414):** bločky k výdavku — handlers v
        // `rest_expenses`. **Aditívne:** existujúce cesty sa nemenia;
        // `attachments` je statický úsek pod `{id}` (matchit 0.8 dáva
        // statickému prednosť). Práva (requester/manažér, po schválení
        // len manažér) stráži `expense_attachments::gate` tou istou
        // funkciou pre WS aj REST (D-37).
        .route(
            "/m/finance/books/{b}/expenses/{id}/attachments",
            get(rest_expenses::list_expense_attachments)
                .post(rest_expenses::add_expense_attachment)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/expenses/{id}/attachments/{a}",
            delete(rest_expenses::remove_expense_attachment),
        )
        // **WI 276 (F20.4 rez 2):** prepojenie faktúr s platbami — handlers
        // v dcérskom module `rest_payment_link`. **Aditívne:** žiadna
        // existujúca cesta sa nemení; `payment-links` je statický úsek
        // vedľa `expenses`/`invoices` (matchit 0.8 dáva statickému prednosť
        // pred dynamickou `{t}`/`{a}`). Rovnaký strop tela `MAX_OP_BYTES`.
        .route(
            "/m/finance/books/{b}/payment-links",
            get(rest_payment_link::list_payment_links)
                .post(rest_payment_link::create_payment_link)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/payment-links/{id}",
            delete(rest_payment_link::unlink_payment_link)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 278 (F20.2/F20.6):** nastavenie knihy v `fin_setting` —
        // handler v dcérskom module `rest_book_setting`. **Aditívne:**
        // sesterská cesta k `…/settings`, nie jej rozšírenie — `fin_book`
        // má osem verziovaných stĺpcov, `fin_setting` má kľúče bez verzie.
        // `book-settings` je statický úsek (matchit 0.8), rovnaký strop
        // tela `MAX_OP_BYTES` ako ostatné zápisy.
        .route(
            "/m/finance/books/{b}/book-settings",
            get(rest_book_setting::get_book_settings)
                .put(rest_book_setting::update_book_setting)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 349 (F18k rez 2A):** REST dvere nad asset doménou — handler
        // v dcérskom module `rest_assets`. Pravidlá rieši tá istá
        // `assets::validate_shape` + `assets::gate` ako na WS ceste (D-37);
        // append + validáciu + bránu + aplikáciu v jednej transakcii nesie
        // `submit`. `assets` je statický úsek (matchit 0.8), rovnaký strop
        // tela `MAX_OP_BYTES` ako ostatné zápisy. `DELETE` je kôš (D-09).
        .route(
            "/m/finance/books/{b}/assets",
            get(rest_assets::list_assets)
                .post(rest_assets::create_asset)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/assets/{a}",
            get(rest_assets::get_asset)
                .put(rest_assets::update_asset)
                .delete(rest_assets::trash_asset)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 496 (F18k):** obnova majetku z koša — `POST …/restore`,
        // sesterská cesta k `…/assets/{a}` (nie jej rozšírenie), rovnaký
        // strop tela `MAX_OP_BYTES` ako ostatné zápisy a tá istá write-cesta
        // `submit` → `assets::validate_shape` + `assets::gate` (D-37).
        .route(
            "/m/finance/books/{b}/assets/{a}/restore",
            post(rest_assets::restore_asset).layer(axum::middleware::from_fn_with_state(
                MAX_OP_BYTES,
                crate::api::route_body_limit,
            )),
        )
        // **WI 350 (F18l MR b):** investičné dvere — handler v dcérskom
        // module `rest_stocks`. GET: pravidlá knižnice rozhoduje
        // `require_member`, neexistujúca akcia je 404 `stock_not_found`
        // (D-127). POST: každá zápisová cesta modulu nesie `route_body_limit`
        // s `MAX_OP_BYTES` (rovnaký strop ako WS aj majetky) a ide cez
        // `rest_accounts::submit` — žiadna vlastná append cesta.
        .route(
            "/m/finance/books/{b}/stocks",
            get(rest_stocks::list_stocks)
                .post(rest_stocks::create_stock)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/stocks/{s}",
            get(rest_stocks::get_stock),
        )
        .route(
            "/m/finance/books/{b}/stocks/{s}/close",
            post(rest_stocks::close_stock).layer(axum::middleware::from_fn_with_state(
                MAX_OP_BYTES,
                crate::api::route_body_limit,
            )),
        )
        .route(
            "/m/finance/books/{b}/stocks/{s}/reopen",
            post(rest_stocks::reopen_stock).layer(axum::middleware::from_fn_with_state(
                MAX_OP_BYTES,
                crate::api::route_body_limit,
            )),
        )
        .route(
            "/m/finance/books/{b}/stocks/{s}/prices",
            get(rest_stocks::list_prices)
                .post(rest_stocks::create_price)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        .route(
            "/m/finance/books/{b}/stocks/{s}/trades",
            get(rest_stocks::list_trades)
                .post(rest_stocks::create_trade)
                .layer(axum::middleware::from_fn_with_state(
                    MAX_OP_BYTES,
                    crate::api::route_body_limit,
                )),
        )
        // **WI 351:** uložené filtre — handlers v dcérskom module
        // `rest_saved_filters`. **Aditívne:** žiadna existujúca cesta sa
        // nemení; `saved-filters` je statický úsek vedľa dynamickej
        // `{t}`/`{a}` (matchit 0.8 dáva statickému prednosť — vzor
        // `invoices`/`projects` vyššie), kolízia nenastáva. Telo POSTu je
        // malý JSON (meno + kritériá); strop `MAX_PARAMS_JSON_BYTES` (4 KiB)
        // rieši **handler** menovitou chybou 413 s `limit_bytes` — transportný
        // strop routy netreba a globálny `GLOBAL_BODY_LIMIT_BYTES` sa
        // nezvyšuje.
        .route(
            "/m/finance/books/{b}/saved-filters",
            get(rest_saved_filters::list_saved_filters)
                .post(rest_saved_filters::create_saved_filter),
        )
        .route(
            "/m/finance/books/{b}/saved-filters/{filter_id}",
            delete(rest_saved_filters::delete_saved_filter),
        )
        .route(
            "/m/finance/books/{b}/saved-filters/{filter_id}/use",
            post(rest_saved_filters::use_saved_filter),
        )
}

// --- brána: jediny rozcestnik pre WS aj REST -----------------------------

/// **Jediné miesto**, ktoré rozhoduje, ktorá brána platí pre ktorú operáciu.
/// Volá ju WS `pre_append_check` aj REST `submit`.
///
/// Pred týmto rozcestníkom volal REST `accounts::gate` na každú operáciu a
/// tá neznámy typ vrátila ako `ucety: neznamy typ 'tag_create'` — štítky
/// cez REST vôbec nefungovali a chyba tvrdila niečo o účtoch. Dva
/// rozcestníky (jeden pre WS, druhý pre REST) by sa rozšli a chytil by to
/// až test druhej rodiny operácií.
pub fn gate_op(
    conn: &rusqlite::Connection,
    op: &FinOp,
    author_hex: &str,
    book_known: bool,
    limits: &myhsn_core::modules::ModuleLimits,
) -> Result<(), ModuleOpError> {
    // **WI 539 (D-64, podmienka 1 rozhodnutia #6508):** expirovaný prístup
    // končí hlasným `access_expired` **pred** rodinnými bránami — inak by
    // rodinná brána povedala `not_member`/`not_manager`, čo by bola
    // klamlivá diagnóza (člen predsa členom je, len mu vypršal čas). WS
    // cestu kryje aj [`pre_append_check`] (3b) pred typovým matchom; tento
    // ramen je **REST** polovica tej istej brány (`submit_core` volá
    // gate_op priamo, bez pre_append_check). Rovnaké dvere pre oba kanály
    // (D-37).
    if let Some(vu) = member_valid_until(conn, &op.book_id, author_hex)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
    {
        if is_access_expired(vu, now_millis()) {
            return Err(ModuleOpError::new(format!(
                "access_expired: clensky pristup k knihe vyprsal (valid_until {vu} epoch ms)"
            )));
        }
    }
    if accounts::is_account_op(&op.op_type) {
        accounts::gate(conn, op, author_hex, book_known)
    } else if tags::is_tag_op(&op.op_type) {
        tags::gate(conn, op, author_hex, book_known)
    } else if payees::is_payee_op(&op.op_type) {
        payees::gate(conn, op, author_hex, book_known)
    } else if payee_rules::is_rule_op(&op.op_type) {
        // WI 569 (MYHSN-102): rules — stav a rola v `payee_rules::gate`.
        payee_rules::gate(conn, op, author_hex, book_known)
    } else if categories::is_category_op(&op.op_type) {
        categories::gate(conn, op, author_hex, book_known)
    } else if fields::is_field_op(&op.op_type) {
        fields::gate(conn, op, author_hex, book_known)
    } else if attachments::is_attachment_op(&op.op_type) {
        // F18g: limity podáva uzol (F17b) — brána nečíta TOML, dostane
        // vyriešené `ModuleLimits` od WS aj REST volajúceho.
        attachments::gate(conn, op, author_hex, book_known, limits)
    } else if plans::is_plan_op(&op.op_type) {
        // F18h rez 2 (WI 59): plány — rola + existencia knihy/účtu.
        plans::gate(conn, op, author_hex, book_known)
    } else if budgets::is_budget_op(&op.op_type) {
        // F18j rez 2 (WI 61): rozpočty — rola + existencia knihy/kategórie,
        // mena a mierka voči knihe (D-74/D-75).
        budgets::gate(conn, op, author_hex, book_known)
    } else if invoices::is_invoice_op(&op.op_type) {
        // **WI 262 (F20.1 rez 1):** faktúry — rola + existencia knihy,
        // unikátne číslo dokladu, referencia na príjemcu a kategórie
        // položiek. Rovnaké dvere pre WS aj REST (D-37).
        invoices::gate(conn, op, author_hex, book_known)
    } else if projects::is_project_op(&op.op_type) {
        // **WI 265 (F20.3):** projekty a nákladové strediská — rola +
        // existencia knihy, unikátne meno v druhu (case-insensitive, koš
        // uvoľňuje), nemenný `kind`, kôš. Rovnaké dvere pre WS aj REST
        // (D-37).
        projects::gate(conn, op, author_hex, book_known)
    } else if expenses::is_expense_op(&op.op_type) {
        // **WI 267 (F20.2 rez 2):** vydavky — rola (Vlastník/Správca),
        // zákaz samoschválenia, prah a počet schvaľovateľov z `fin_setting`,
        // jeden konečný verdikt per schvaľovateľ, `expected_version` pri
        // updatoch a odvodený status. Rovnaké dvere pre WS aj REST (D-37).
        expenses::gate(conn, op, author_hex, book_known)
    } else if payment_pairing::is_payment_link_op(&op.op_type) {
        // **WI 276 (F20.4 rez 2):** prepojenie faktúr s platbami — rola
        // (Vlastník/Správca), existencia a kôš oboch nôh, slot dvojice
        // (PK), menová invarianta (noha = mena transakcie = mena faktúry,
        // žiadny FX) a súčtové invarianty (a)/(b) pred zápisom. Rovnaké
        // dvere pre WS aj REST (D-37).
        payment_pairing::gate(conn, op, author_hex, book_known)
    } else if book_setting::is_book_setting_op(&op.op_type) {
        // **WI 278 (F20.2/F20.6):** nastavenie knihy v `fin_setting` —
        // existencia knihy (fail-closed 404 pre nečlena) a **existujúce**
        // právo `settings_update` (Vlastník/Správca); 403 `not_manager`
        // patrí členovi bez role. Hodnota sa overuje tým istým parserom
        // ako čítanie. Rovnaké dvere pre WS aj REST (D-37).
        book_setting::gate(conn, op, author_hex, book_known)
    } else if op.op_type == "import_undo" {
        // **WI 300 (G5e, #3809):** kompenzácia importnej dávky — rola
        // (Vlastník/Správca, tá istá matica ako `import_commit`) a existencia
        // cieľa (D-37: tichý 0-row DELETE by bol klamanie logu). **Tento
        // explicitný ramen je bezpečnostne nutný:** fallback `else { Ok(()) }`
        // by nechal `import_undo` prejsť bránou bez kontroly role — a tvrdé
        // zmazanie riadkov bez kontroly je presne to, čomu brána vládne.
        mmex_import::gate_undo(conn, op, author_hex, book_known)
    } else if assets::is_asset_op(&op.op_type) {
        // **WI 349 (F18k rez 1):** majetok — rola (Vlastník/Správca),
        // existencia knihy a majetku, unikátne živé meno, `expected_version`,
        // referencia na **majetkový** účet s tou istou menou (rozhodnutie 3
        // domény) a poradie dátumov (uzavretie/ukotvenie nesmie predchádzať
        // vzniku). Rovnaké dvere pre WS aj REST (D-37); fallback `Ok(())` by
        // nechal inventúru zapisovať bez kontroly role.
        assets::gate(conn, op, author_hex, book_known)
    } else if investments::is_investment_op(&op.op_type) {
        // **WI 350 (F18l rez 1 krok 2, #4840):** investície — rola (dva
        // riadky matice: `stock_*` inventúra → Vlastník/Správca,
        // `trade_*`/`price_set` zápisy do investičného účtu → aj
        // Účtovník/Člen), existencia akcie a investičného účtu, D-43 zámok
        // k dátumu obchodu, kolízie `trade_id`/`lot_id`/cenového bodu
        // menom pred zápisom a `expected_version` pri close/reopen.
        // **Tento ramen je bezpečnostne nutný:** fallback `else { Ok(()) }`
        // by nechal obchody prejsť bez kontroly role — test
        // `wi350_ziaden_investicny_op_neskonci_v_fallbacku` to meria.
        investments::gate(conn, op, author_hex, book_known)
    } else if expense_attachments::is_expense_attachment_op(&op.op_type) {
        // **WI 532 (D-100, #6414 — návrh A):** bločky k výdavkom — rola
        // (Vlastník/Správca; brána navyše pripúšťa requestera výdavku),
        // stav výdavku (add nie je možný v koši ani po zrušení; remove po
        // schválení len manažér), media kontroly a **zdieľaná kvóta per
        // kniha** (`attachments::book_bytes_used`). Rovnaké dvere pre WS
        // aj REST (D-37); fallback `Ok(())` by nechal bločky zapisovať
        // bez kontroly.
        expense_attachments::gate(conn, op, author_hex, book_known, limits)
    } else if book_rates::is_book_rate_op(&op.op_type) {
        // **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy
        // — existencia knihy, rola (Vlastník/Správca, rovnaká hladina ako
        // `import_commit`) a invarianta normalizácie (strana `to` páru =
        // base mena knihy, #6783 bod 6). Fallback `Ok(())` by nechal kurzy
        // zapisovať bez kontroly — tento ramen je bezpečnostne nutný (ta
        // istá pasca ako pri `asset_*`/investíciách, WI 349/350).
        book_rates::gate(conn, op, author_hex, book_known)
    } else {
        Ok(())
    }
}

// --- model operácie -------------------------------------------------------

/// Parsnutá `fin.op` operácia. `data` je typovo špecifický objekt —
/// projekcia z neho číta **len** to, čo deklaruje typ; nič sa nedeje
/// vedľajšími efektmi mimo `apply_op`.
#[derive(Clone, Debug)]
pub struct FinOp {
    pub op_id: String,
    pub op_type: String,
    pub book_id: String,
    pub ts: i64,
    pub by: String,
    pub expected_version: Option<i64>,
    pub data: Value,
}

// WI 125 rebaz na main — **aditívne**: 34 typov mainu (vr. `category_update`
// z !92 a `plan_create`/`plan_delete` z !88) + `category_trash` (WI 125) = 35.
// WI 61 rez 2 — **aditívne**: + `budget_set`/`budget_delete` (WI 61) = 37.
// WI 262 (F20.1 rez 1) — **aditívne**: + `invoice_create`/`invoice_update` = 39.
// WI 265 (F20.3) — **aditívne**: + `project_create`/`project_update` = 41.
// WI 267 (F20.2 rez 2) — **aditívne**: + `expense_create`/`expense_update`/
// `expense_approve` = 44.
// WI 276 (F20.4 rez 2) — **aditívne**: + `payment_link_create`/
// `payment_link_unlink` = 46.
// WI 278 (F20.2/F20.6) — **aditívne**: + `book_setting_set` = **47**.
// Karta pripúšťala aj `book_setting_unset` (= 48); padlo to na rozhodnutí,
// že štyri nastaviteľné kľúče majú documented default dosiahnuteľný
// **absenciou** riadka a `unset` by bol druhá cesta k tej istej hodnote —
// druhý pár pravidiel, ktorý sa raz rozíde s prvým (a rebuild túto tabuľku
// nemaže, takže „vymazanie“ by sa nedalo replayovať, len ticho zničiť).
// Dĺžka sa počítá, nikdy nie `-X ours`/`-X theirs`: skrátenie poľa sa navenok
// prejaví až ako E0308 pri ďalšom pridaní typu.
//
// **WI 300 (G5e, rozhodnutie #3809):** `import_undo` je 48. typ — **appenduje
// sa na koniec**, žiadne prečíslovanie (D-126: nové hlavičky na koniec,
// abeceda sa rozširuje aditívne; predchodca: `book_setting_set` 46→47 vo WI
// 278). Piny počtu v testoch `finance_wi267_expenses_write` a
// `finance_wi270_pairing_domain` presunuté na 48 — písomné OK podmienky 1
// rozhodnutia #3735.
//
// **WI 339 (F18e rez 4):** `payee_merge` je 49. typ — opäť **append na
// koniec**, žiadne prečíslovanie. Karta výslovne pripúšťa nový op typ v
// `OP_TYPES` a zakazuje migráciu; obe sú splnené, merge nepotrebuje novú
// tabuľku ani stĺpec, len presúva existujúce cudzie kľúče (žiadne V21).
// Piny počtu v dvoch testoch presunuté 48→49 tou istou cestou ako WI 300.
//
// **WI 349 (F18k rez 1):** `asset_create` / `asset_update` / `asset_trash`
// sú typy 50 – 52 — opäť **append na koniec**, žiadne prečíslovanie. Karta
// pýta novú tabuľu (V22) aj opy, nie migráciu existujúceho obsahu. Piny
// počtu (`finance_wi267_expenses_write`, `finance_wi270_pairing_domain`,
// `finance_wi338_reminder_log`) presunuté 49→52 tou istou cestou ako WI 300
// a WI 339.
//
// **WI 350 (F18l rez 1 krok 2):** investície — `stock_create` /
// `stock_close` / `stock_reopen` / `trade_buy` / `trade_sell` /
// `trade_cash` / `price_set` sú typy **53 – 59**, opäť append na koniec
// (D-126). Tabule dodal krok 1 (V23, OK riaditeľa #4840); tento rez k nim
// pridáva operácie. Piny počtu (wi267/wi270/wi338) presunuté 52→59 tou
// istou cestou, s atribúciou WI 350.
//
// **WI 496 (F18k):** `asset_restore` je **60. typ** — opäť append na koniec,
// žiadne prečíslovanie (D-126). Karta pýta obnovu majetku z koša ako
// samostatný op typ (variant A), nie inverzné pole `asset_trash`. Piny
// počtu (wi267/wi270/wi338) presunuté 59→60 tou istou cestou ako WI 300,
// WI 339 a WI 350.
//
// **WI 532 (D-100, rozhodnutie #6414 — návrh A):** `expense_attachment_add`
// / `expense_attachment_remove` sú typy **61 – 62** — opäť append na koniec,
// žiadne prečíslovanie (D-126). Karta výslovne pýta dve opy („nové opy
// (aditívne do OP_TYPES)“) a novú tabuľku (V27). Piny počtu (wi267/wi270/
// wi338) presunuté 60→62 tou istou cestou ako WI 300, WI 339, WI 350 a
// WI 496.
//
// **WI 389 MR1 (rozhodnutie director-a #6783):** `book_rate_upsert` je
// **63. typ** — opäť append na koniec, žiadne prečíslovanie (D-126).
// Karta výslovne pýta per-knihové kurzy z MMEX zapisované **cez ops**
// (#6783 bod 1) a novú tabuľku (V30). Piny počtu (wi270/wi338/wi350)
// presunuté 62→63 tou istou cestou ako WI 300, WI 339, WI 350, WI 496 a
// WI 532.
const OP_TYPES: [&str; 66] = [
    "book_create",
    "book_settings_update",
    "member_add",
    "member_remove",
    "owner_transfer",
    // F18c (MYHSN-78): účty a transakcie — tvar validuje `accounts::validate_shape`,
    // stav a rola až v `pre_append_check` (`accounts::gate`).
    "account_create",
    "account_update",
    "account_trash",
    "txn_create",
    "txn_update",
    "txn_delete",
    // F18e rez 3 (MYHSN-80): štítky. Tvar validuje `tags::validate_shape`,
    // stav a rola `tags::gate`.
    "tag_create",
    "tag_update",
    "tag_delete",
    "tag_merge",
    "tag_attach",
    "tag_detach",
    // F18e rez 1 (MYHSN-80 / WI 124): príjemcovia. **Aditívne** — existujúce
    // typy sa nepremenovali. Tvar validuje `payees::validate_shape`, stav a
    // rola `payees::gate`.
    "payee_create",
    "payee_update",
    "payee_trash",
    // F18e rez 1 (MYHSN-80 / WI 56): vnorené kategórie. **Aditívne** —
    // existujúce typy sa nepremenovali. Tvar validuje
    // `categories::validate_shape`, stav a rola `categories::gate`.
    // Kategórie dosiaľ žiadnu vlastnú operáciu nemali (vznikali implicitne
    // z `book_create`); strom ich robí entitou s životným cyklom, ktorý
    // log vie opakovať (D-35).
    "category_create",
    "category_move",
    // **WI 168 (MYHSN-80):** premenovanie kategórie. **Aditívne** — FE rez
    // MYHSN-80 (WI 164) operáciu očakával a hlasne odmietol poslať čokoľvek,
    // pretože uzol ju nepoznal. Mení len `name`; `path`/`depth` sa nedotýka,
    // lebo materializovaná cesta je z ID, nie z mien. Bez migrácie, bez bumpu
    // `FIN_PROJECTION_VERSION` (dôvod v `categories::apply_update`).
    "category_update",
    "category_trash",
    // F18f (MYHSN-81): vlastné polia — definície (slovník) a hodnoty.
    // Tvar validuje `fields::validate_shape`, stav a rolu `fields::gate`.
    "field_create",
    "field_update",
    "field_delete",
    "field_value_set",
    "field_value_clear",
    // WI 90 (F18 cross-book): prevod medzi dvoma knihami. **Aditívne** —
    // existujúce typy sa nepremenovali ani nepresunuli. Tvar validuje
    // `accounts::validate_shape`, stav a obe role `accounts::gate` (len REST;
    // WS prichádzajúci `txn_transfer` odmieta `pre_append_check` kódom
    // `transfer_ws_unsupported`, kým jadro nepodporí dva záznamy na frame).
    "txn_transfer",
    // F18i rez 1 (MYHSN-84 / WI 60): **hromadné odsúhlasenie** výpisu
    // (doc 1018 §2.9 „Odsúhlasiť“ / „Odsúhlasiť neskôr“). **Aditívne** —
    // existujúce typy sa nepremenovali. Tvar validuje
    // `accounts::validate_shape` (zoznam s tvrdým stropom 500), stav,
    // rola a zámok D-43 pre každú položku `accounts::gate`.
    "txn_reconcile",
    // F18g rez 1 (MYHSN-82 / WI 58): prílohy transakcií. **Aditívne** —
    // existujúce typy sa nepremenovali. Tvar validuje
    // `attachments::validate_shape`, stav, rola a kvóta per kniha
    // `attachments::gate`. Blob žije v media vrstve (trieda 3), operácia
    // len viaže a povýši.
    "attachment_add",
    "attachment_remove",
    // F18h rez 2 (MYHSN-83 / WI 59): plánované transakcie. **Aditívne** —
    // existujúce typy sa nepremenovali. Plán je metadáta operácie v
    // existujúcom logu (`plan_create`/`plan_delete`); projekcia ho v tomto
    // reze nematerializuje — materializácia by bola nová tabuľka, teda
    // V14 (D-100), ktoré tento rez zámerne nerobí. Tvar validuje
    // `plans::validate_shape`, stav a rola riadok v `gate_op`.
    "plan_create",
    "plan_delete",
    // F18j rez 2 (MYHSN-85 / WI 61): rozpočty. **Aditívne** — existujúce
    // typy sa nepremenovali. Rozpočet je metadáta operácie v existujúcom
    // logu (`budget_set`/`budget_delete`); projekcia ho v tomto reze
    // nematerializuje — materializácia by bola nová tabuľka, teda V15
    // (D-100), ktoré tento rez zámerne nerobí (na rozdiel od plánu tu
    // skutočnosť materializovaná je: `fin_transaction`, a čerpanie počíta
    // doména rez 1 z transakcií). Tvar validuje `budgets::validate_shape`,
    // stav a rola riadok v `gate_op`.
    "budget_set",
    "budget_delete",
    // **WI 262 (F20.1 rez 1):** faktúry. **Aditívne** — existujúce typy sa
    // nepremenovali. Na rozdiel od plánu a rozpočtu tu projekcia **je**
    // materializovaná (`fin_invoice` + `fin_invoice_item`, migrácia V16):
    // faktúra je doklad s číslom a položkami, nie metadáta transakcie.
    // Tvar validuje `invoices::validate_shape`, stav a rola `invoices::gate`.
    "invoice_create",
    "invoice_update",
    // **WI 265 (F20.3):** projekty a nákladové strediská. **Aditívne** —
    // existujúce typy sa nepremenovali. Projekcia je materializovaná
    // (`fin_project`, migrácia V18); väzba na transakciu nie je samostatný
    // typ — je to aditívne pole `project_id` na `txn_create`/`txn_update`,
    // ktoré stráža ich vlastná brána (`projects::check_project_ref`).
    // Tvar validuje `projects::validate_shape`, stav a rola `projects::gate`.
    "project_create",
    "project_update",
    // **WI 267 (F20.2 rez 2):** vydavky. **Aditívne** — existujúce typy sa
    // nepremenovali. Projekcia je materializovaná (`fin_expense` +
    // append-only `fin_expense_approval`, migrácia V19 na slote 19, D-153
    // po merge `130!174`). Tvar validuje `expenses::validate_shape`, stav
    // a rola `expenses::gate`.
    "expense_create",
    "expense_update",
    "expense_approve",
    // **WI 276 (F20.4 rez 2):** prepojenie faktúr s platbami. **Aditívne**
    // — existujúce typy sa nepremenovali. Projekcia je materializovaná
    // (`fin_payment_link`, migrácia V20 na slote 20, písomné OK M2 #3365).
    // Tvar validuje `payment_pairing::validate_shape`, stav a rola
    // `payment_pairing::gate`.
    "payment_link_create",
    "payment_link_unlink",
    // **WI 278 (F20.2/F20.6):** nastavenie knihy v `fin_setting`. **Aditívne**
    // — existujúce typy sa nepremenovali a **žiadna nová migrácia**: tabuľku
    // vytvoril `expenses::MIGRATION_V19` (slot 19) a až doteraz do nej nikto
    // nepísal. Projekcia je upsert do `fin_setting` — **mimo feedu súčtu**
    // (konfigurácia, nie obsah; `FIN_PROJECTION_VERSION` sa preto nebumpuje).
    // Do feedu nepatrí ani potom, čo ju začala písať operácia — definícia
    // obsahu sa zmenou nastavenia nemení (D-35/D-59). Rebuild ju **maže**
    // a replay ju obnovuje z logu (WI 372, rozhodnutie #5799).
    // Tvar validuje `book_setting::validate_shape` tými istými parsermi ako
    // čítanie, stav a rola `book_setting::gate` cez existujúce právo
    // `settings_update`.
    "book_setting_set",
    // **WI 300 (G5e, rozhodnutie #3809, varianta 4):** kompenzácia importnej
    // dávky. Emituje ju výhradne knižnica `mmex_import::undo_import` (REST
    // `POST .../import/undo`); WS cesta ju odmieta menovitým kódom
    // (`pre_append_check`, precedent `transfer_ws_unsupported`), lebo
    // kompenzácie musia ísť dávka-naraz v jednej transakcii — nie po
    // jednej operácii z frame. Tvar validuje `mmex_import::validate_undo_shape`,
    // stav a rola `mmex_import::gate_undo`, aplikácia `mmex_import::apply_undo`
    // (tvrdé zmazanie riadkov dávky — dôvod meraný a odôvodnený v #3809:
    // kôš by historické as-of pohľady nechával s peniazmi z vráteného
    // importu).
    "import_undo",
    // **WI 339 (F18e rez 4):** zlúčenie príjemcov. **Aditívne** a na konci.
    // Žiadna nová migrácia — merge presúva existujúce cudzie kľúče
    // (`fin_transaction.payee_id`, `fin_tx_split.payee_id`,
    // `fin_expense.payee_id`, `fin_invoice.counterparty_id`,
    // `fin_field_value.entity_id`) a zdroj soft-zmaže (`active = 0`, D-09).
    // Tvar validuje `payees::validate_shape`, stav a rola `payees::gate`,
    // aplikácia `payees::apply_merge`.
    "payee_merge",
    // **WI 349 (F18k rez 1):** majetok. **Aditívne** a na konci — 50., 51.,
    // 52. typ, žiadne prečíslovanie (D-126). Na rozdiel od plánu a rozpočtu
    // tu projekcia **je** materializovaná (`fin_asset`, migrácia V22 na slote
    // 22, D-62): majetok je inventúrny záznam s hodnotou v čase, nie metadáta
    // transakcie. Tvar validuje `assets::validate_shape`, stav a rola
    // `assets::gate`, aplikácia `assets::apply`. **REST routy v tomto MR nie
    // sú** (druhé MR) — operácia je zatiaľ čitateľná len z logu a z projekcie.
    "asset_create",
    "asset_update",
    "asset_trash",
    // **WI 350 (F18l rez 1 krok 2, OK riaditeľa #4840):** investície.
    // **Aditívne** a na konci — 53. – 59. typ, žiadne prečíslovanie (D-126).
    // Tabule `fin_stock`/`fin_trade`/`fin_price` materializuje migrácia V23
    // (krok 1); tento rez k nim pridáva operácie. Tvar validuje
    // `investments::validate_shape` (kódy `effect`/`source` **podľa
    // domény**, kusy a ceny kanonický TEXT, `gross_minor` payload nenosí —
    // počíta ho doména), stav a rolu `investments::gate` (jeden riadok
    // matice: všetky investičné zápisy → Vlastník/Správca, `not_manager`;
    // WI 432 / rozhodnutie #5037), aplikácia `investments::apply`.
    // `stock_close`/`stock_reopen` sú **bez dátumu** — `closed_at` na
    // `fin_stock` nie je, optimistický zámok drží `version`. **REST routy
    // v tomto MR nie sú** (MR b) — operácie zatiaľ vedú len WS a log.
    "stock_create",
    "stock_close",
    "stock_reopen",
    "trade_buy",
    "trade_sell",
    "trade_cash",
    "price_set",
    // **WI 496 (F18k):** obnova majetku z koša. **Aditívne** a na konci —
    // 60. typ, žiadne prečíslovanie (D-126). Žiadna nová migrácia: kôš už
    // v schéme je (`fin_asset.trashed_at`, V22), obnova je len ďalší zápis
    // do tej istej tabule. Tvar validuje `assets::validate_shape`, stav a
    // rola `assets::gate` (právo `asset_trash` — obnovuje len ten, kto smel
    // vyhodiť), aplikácia `assets::apply` → `apply_restore` vymaže
    // `trashed_at` a **nesiahne** na `closed_at` (kôš a uzávera sú dve
    // rôzne skutočnosti, #4581). `fin_asset` je vo feede súčtu, preto je
    // rebuild tou istou operáciou ako živá cesta — merané, nie tvrdene.
    "asset_restore",
    // **WI 532 (D-100, rozhodnutie #6414 — návrh A):** bločky k výdavkom.
    // **Aditívne a na konci** — 61. a 62. typ, žiadne prečíslovanie
    // (D-126). Nová tabuľka `fin_expense_attachment` (V27) — blok je
    // media trieda 3 viazaný na výdavok, kvóta per kniha zdieľaná s
    // prílohami transakcií. Remove je **trash** (D-36), nie hard delete.
    // Tvar validuje `expense_attachments::validate_shape`, stav/rola/
    // kvóta `expense_attachments::gate`, aplikácia
    // `expense_attachments::apply`.
    "expense_attachment_add",
    "expense_attachment_remove",
    // **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihový kurz z
    // MMEX importu. **Aditívne a na konci** — 63. typ, žiadne
    // prečíslovanie (D-126). Nová tabuľka `fin_book_rate_history` (V30);
    // zápis **iba cez ops** (#6783 bod 1 — undo/backup stoja na replay
    // logu, priamy INSERT by ich prolomil). Tvar validuje
    // `book_rates::validate_shape`, stav/rola/invarianta base
    // `book_rates::gate`, aplikácia `book_rates::apply` (INSERT OR
    // REPLACE — upsert sémantika PK). WS cesta typ odmieta menovitým
    // kódom (import má dávkovú semantiku — undo odstraňuje kurzy dávky).
    "book_rate_upsert",
    // **WI 569 (MYHSN-102, F18i učiace sa rules):** `rule_create` /
    // `rule_update` / `rule_delete` — 64.–66. typ, opäť **append na
    // koniec**, žiadne prečíslovanie (D-126). Tvar validuje
    // `payee_rules::validate_shape`, stav a rola `payee_rules::gate`.
    // Piny počtu (wi267/wi270/wi278/wi350/wi389) posunuté 63→66 tou istou
    // cestou ako WI 300, WI 339, WI 350, WI 496 a WI 532.
    "rule_create",
    "rule_update",
    "rule_delete",
];

// --- matika rolí (doc 1018 §4, D-35) ---------------------------------------

/// Päť rolí v knihe: Vlastník/Správca/Účtovník/Člen/Čitateľ. Uchovávame
/// **kanonické SIMPLE kódy** (text) — `fin_member.role` je TEXT a log
/// nesie tie isté kódy, teda je stav čitateľný späť bez tabuliek.
const ROLES: [&str; 5] = ["owner", "manager", "accountant", "member", "reader"];

/// Roly, ktoré možno **pridať** (`member_add`); `owner` nie — ten sa
/// mení výslovne cez `owner_transfer` (inak by sa dal zlúčiť oprávnenia).
const ASSIGNABLE_ROLES: [&str; 4] = ["manager", "accountant", "member", "reader"];

/// Legacy aliasy prvého rezu (owner/editor/viewer) → kanonické kódy.
/// Prijímame na vstupe a normalizujeme v projekcii, aby starí klienti
/// (aj starý log pri rebuildu) nedostali inú projekciu než migrácia v2.
fn canonical_role(role: &str) -> &str {
    match role {
        "editor" => "member",
        "viewer" => "reader",
        other => other,
    }
}

/// Roly akceptované na vstupe `member_add` (kanonické + aliasy).
fn is_assignable_role(role: &str) -> bool {
    ASSIGNABLE_ROLES.contains(&role) || matches!(role, "editor" | "viewer")
}

/// **Matica tohto rezu** (doc 1018 §4) — jediný zdroj pravdy pre brány.
/// Akcie, ktoré tento rez implementuje; stĺpce transakcie/účty/export/
/// mazanie knihy prídu s ďalšími rezmi (per-účet povolenia pre
/// `member`/`reader` sú **TODO** — účty ešte neexistujú):
///
/// | akcia \ rola        | owner | manager | accountant | member | reader |
/// |---------------------|-------|---------|------------|--------|--------|
/// | čítať knihu/nast./členov | áno | áno | áno | áno | áno |
/// | nastavenia knihy (update) | áno | áno | nie | nie | nie |
/// | členovia (add/remove)     | áno | áno (nie ownera) | nie | nie | nie |
/// | prevod vlastníctva        | áno | nie | nie | nie | nie |
/// | založiť knihu             | hociktorý aktívny účet (nie je to akcia v knihe) |
/// | **záloha / stiahnutie archívu (F18p)** | áno | áno | nie | nie | nie |
///
/// F18p: `backup`/`backup_download` sú správa knihy (archív obsahuje celý
/// log vrátane členstva a nastavenia) — matica ich stavia na riadok
/// Správcu. **Obnova** (`restore`) je od B1 (M2, pozn. 1028) takisto
/// manager-úroveň na **zdrojovej** knihe: archív v knižnici patrí pod práva
/// zdroja a obnova rebuilduje projekciu zo zdrojového logu. Hex upload
/// (`archive_hex`) zostáva právo zakladať — tam žiadna zdrojová kniha nie
/// je, bajty už sú v rukách volajúceho.
/// | účty (create/update/trash) | áno | áno | nie | nie | nie |
/// | transakcie (create/update/delete) | áno | áno | áno | áno | nie |
/// | **faktúry (create/update, WI 262)** | áno | áno | áno | nie | nie |
/// | **projekty (create/update, WI 265)** | áno | áno | áno | nie | nie |
///
/// Projekty a nákladové strediská (karta F20.3) majú tú istú maticu ako
/// faktúry: zapisuje Vlastník/Správca/**Účtovník**, nie Člen; čítanie smie
/// akákoľvek rola vrátane Čitateľa (cez `require_member`). Väzba
/// transakcie na projekt (`project_id`) dedí práva transakcie — je to pole
/// `txn_create`/`txn_update`, nie samostatný typ.
///
/// Faktúry zapisuje Účtovník (karta F20.1: „účtovník faktúry píše“), ale
/// **nie Člen** — na rozdiel od transakcií je faktúra doklad s daňovými
/// náležitosťami, nie záznam spotreby. Čítanie smie akákoľvek rola
/// (aj Čitateľ), preto čítacie cesty idú cez `require_member`.
///
/// F18c (MYHSN-78) priniesla stĺpce účty a transakcie. Matica je **jediné**
/// miesto, kde sa rozhoduje: WS brána (`accounts::gate`) aj REST cesty
/// (`rest_accounts`) sa na ňu pýtajú, takže sa nemôže stať, že by jedna
/// cesta púšťala niečo, čo druhá zamietne — to je presne chyba, ktorú D-37
/// zakazuje. Per-účet povolenia pre `member`/`reader` zostávajú TODO.
fn role_allows(role: &str, action: &str) -> bool {
    let role = canonical_role(role);
    match action {
        // čítanie: akákoľvek rola (aj Čitateľ — stĺpec "čítať")
        "book_read" | "settings_read" | "members_list" => ROLES.contains(&role),
        // správa knihy a členstva: owner + Správca (stĺpec "spravovať"/"členovia")
        "settings_update" | "member_add" | "member_remove" => {
            matches!(role, "owner" | "manager")
        }
        // F18p: záloha, stiahnutie archívu aj obnova z archivovaného archívu
        // = správa knihy — owner + Správca, accountant/member/reader
        // dostanú `not_manager` (B1/M2: restore číta archív zdrojovej knihy).
        // **WI 353:** `backup_run` (plánovaná záloha + retencia) je tá istá
        // hladina — matica je fail-closed, neznáma akcia spadne do
        // `_ => false` nižšie, nový riadok ju preto nesmie minúť.
        "backup" | "backup_download" | "backup_run" | "restore" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 251:** náhľad importu = správa knihy, nie zápis obsahu.
        // Náhľad síce nič nezapisuje, ale číta **cudzí súbor v kontexte
        // knihy** a vydáva mapovanie jej budúcich záznamov (ID, počty,
        // stromy) — rovnaká dôveryivosť ako `backup`/`restore`, preto
        // Vlastník + Správca a 403 `not_manager` pre accountant/member/
        // reader. Karta WI 251: „route vyžaduje manažéra knihy“.
        "import_preview" => matches!(role, "owner" | "manager"),
        // **WI 555 (F21-B, doc 1267 §6):** konverzia súboru doplnkom pred
        // importom — rovnaká hladina ako `import_preview`/`import_commit`
        // (Vlastník + Správca). Samostatné meno kódu pre hlasné 403: akcia
        // sa volá `plugin_convert`, nie `import_preview` (jedna pravda =
        // táto matica, jeden názov = akcia, ktorú volajúci robáva).
        "plugin_convert" => matches!(role, "owner" | "manager"),
        // **WI 255 (F19d, D-144):** commit importu = zápis celej knihy
        // naraz (účty, kategórie, príjemcovia, transakcie). Hladina
        // Správcu ako `import_preview`/`backup`: accountant/member/reader
        // dostanú 403 `not_manager`, nečlen 404 `book_not_found`.
        "import_commit" => matches!(role, "owner" | "manager"),
        // **WI 300 (G5e, #3809):** vrátenie importnej dávky je zrkadlo
        // `import_commit` — rovnaká hladina (Vlastník/Správca), lebo undo
        // maže to, čo commit napísal. accountant/member/reader → 403
        // `not_manager`, nečlen → 404 `book_not_found` (rovnaká abeceda,
        // žiadny nový slovník). FE parita `lib/data/roles.dart` je
        // samostatné MR (ohlásené na karte).
        "import_undo" => matches!(role, "owner" | "manager"),
        // **WI 567 (MYHSN-101, bod 1):** report zhody per dávka + export
        // je rovnaká hladina ako `import_undo`/`export` — vydáva per-dávku
        // obsah importu (počty, súčty, vytvorené entity) v cudzom formáte.
        // accountant/member/reader → 403 `not_manager`, nečlen → 404
        // `book_not_found` (rovnaká abeceda, žiadny nový slovník). Matica
        // je fail-closed (`_ => false`), neznáma akcia by prešla nedovolená.
        "import_report" => matches!(role, "owner" | "manager"),
        // **WI 252 (F19, D-64):** export knihy (CSV/QIF/OFX/XML/.mmb) je
        // správa knihy, nie bežné čítanie — vydáva celú knihu naraz v
        // cudzom formáte. Rovnaká hladina ako `backup`/`backup_download`:
        // owner + Správca, accountant/member/reader dostanú `not_manager`.
        "export" => matches!(role, "owner" | "manager"),
        // WI 101 (D-82, rez 1): samostatný kanál príloh. Export aj
        // stiahnutie = správa knihy (owner + Správca). Akcia
        // `attachments_restore_archive` stráži prístup k archívu v
        // knižnici cez práva ZDROJOVEJ knihy (B1 vzor F18p); hex kanál
        // maticu nepotrebuje — je to právo zakladať (hociktorý aktívny
        // účet), lebo obnovená kniha má členstvo len z replayaného logu.
        "attachments_backup" | "attachments_backup_download" | "attachments_restore_archive" => {
            matches!(role, "owner" | "manager")
        }
        // prevod vlastníctva: len Vlastník (matika ho nepridáva Správcovi)
        "owner_transfer" => role == "owner",
        // F18c: účty spravuje Vlastník a Správca (doc 1018 §4 stĺpec "účty")
        "account_create" | "account_update" | "account_trash" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 349 (F18k rez 1):** majetok je inventúrny záznam knihy, nie
        // bežný zápis pohybu — rovnaká hladina ako účty (Vlastník/Správca),
        // Účtovník ani Člen do inventúry nezasahujú. Zlyhanie rolou nesie
        // `not_manager`. (REST mapa `not_manager`/`not_member` cez
        // `is_manage_*_op` príde s routami v druhom MR — zatiaľ tu nie je
        // žiadna REST cesta, ktorá by sa sa na ňu pýtala.)
        // **WI 496:** `asset_restore` je na tom istom riadku — obnovuje to,
        // čo smel vyhodiť, preto zdieľa akciu `asset_trash` (rovnaké péro ako
        // `delete_txn`/`restore_txn` zdieľajúce `txn_delete`).
        "asset_create" | "asset_update" | "asset_trash" | "asset_restore" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 350 (F18l rez 1 krok 2, #4840) + WI 432 (rozhodnutie #5037):**
        // investície tvoria **jeden riadok matice** — všetkých sedem opov
        // (`stock_*`, `trade_*`, `price_set`) zapisuje len Vlastník/Správca
        // a zlyhanie rolou nesie `not_manager`. Dôvod: investície sú majetok
        // knihy — `trade_*` menia jeho objem a `price_set` nastavuje cenu,
        // podľa ktorej sa imanie knihy ukazuje **všetkým** rolám (čítacie
        // feedy). Bežná transakcia je záznam spotreby, do nej Účtovník/Člen
        // píšu smú; investičný zápis naproti tomu disponuje majetkom, a
        // preto stojí na rovnakej hladine ako inventúra majetku (`asset_*`,
        // WI 349 #4768) — s tou zdieľa aj riadok, aj kód `not_manager`.
        // Pôvodné rozdelenie (obchody ako transakcie → aj Účtovník/Člen,
        // `not_member`) rozhodnutie #5037 zrušilo. Čítanie ostáva členovi.
        "stock_create" | "stock_close" | "stock_reopen" => matches!(role, "owner" | "manager"),
        "trade_buy" | "trade_sell" | "trade_cash" | "price_set" => {
            matches!(role, "owner" | "manager")
        }
        // F18c: transakcie zapisuje Vlastník/Správca/Účtovník/Člen, Čitateľ nie.
        // WI 90: `txn_transfer` je transakčný zápis v **oboch** knihách —
        // matica rozhoduje rovnakým riadkom; brána ho volá pre zdrojovú aj
        // cieľovú knihu (bez druhej kontroly by prevod zapisoval do knihy,
        // kde autor nemá právo — to je nález, nie detail).
        // F18g rez 1 (WI 58): príloha je súčasť obsahu transakcie —
        // rovnaké právo ako jej zápis (Čitateľ nie).
        // F18i rez 1 (WI 60): **odsúhlasenie je transakčný zápis** —
        // doc 1018 §4 dáva Účtovníkovi výslovne „smie odsúhlasovať“,
        // Čitateľ nesmie. Hromadná operácia preto stojí na tom istom
        // riadku ako jednotlivá zmena; nie je to spravovanie účtu,
        // takže zlyhanie rolou nesie `not_member` (nie `not_manager`) —
        // rozhoduje `MANAGE_OP_TYPES`, nie druhá kópia matice tu.
        "txn_create" | "txn_update" | "txn_delete" | "txn_transfer"
        | "txn_reconcile" | "attachment_add" | "attachment_remove" => {
            matches!(role, "owner" | "manager" | "accountant" | "member")
        }
        // F18e: slovník štítkov spravuje Vlastník/Správca; priradenie na
        // transakciu je súčasť zápisu transakcie, teda aj Účtovník/Člen
        "tag_create" | "tag_update" | "tag_delete" | "tag_merge" => {
            matches!(role, "owner" | "manager")
        }
        "tag_attach" | "tag_detach" => {
            matches!(role, "owner" | "manager" | "accountant" | "member")
        }
        // F18e rez 1 (WI 124): slovník príjemcov spravuje Vlastník/Správca
        // (rovnako ako slovník štítkov). **Priradenie** príjemcu nie je
        // samostatná operácia — je súčasťou `txn_create`/`txn_update`, ktoré
        // stráže ich vlastný riadok vyššie; preto tu nie je `payee_attach`.
        //
        // **WI 339 (F18e rez 4):** `payee_merge` patrí do toho istého riadku.
        // Karta pýta práva „podľa matice `payee_update`“ a presne to toto je:
        // merge je zásah do slovníka (zruší jeden záznam) a presun väzieb,
        // teda to isté oprávnenie čo `payee_trash`. Účtovník ho nemá —
        // rovnako ako nemá právo príjemcu vypnúť.
        "payee_create" | "payee_update" | "payee_trash" | "payee_merge" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 569 (MYHSN-102):** slovník pravidiel rozpoznania spravuje
        // Vlastník/Správca — rovnaký riadok ako slovník príjemcov (AC:
        // „zápis len rola s právom upravovať knihu").
        "rule_create" | "rule_update" | "rule_delete" => {
            matches!(role, "owner" | "manager")
        }
        // F18e rez 1 (WI 56): slovník/štruktúra kategórií spravuje
        // Vlastník/Správca (rovnako ako slovník príjemcov). **Priradenie**
        // kategórie transakcii zostáva súčasť `txn_create`/`txn_update` —
        // tento rez nemení, ako sa kategória dostáva na transakciu, len
        // pridáva strom a presuny.
        "category_create" | "category_move" | "category_update" | "category_trash" => {
            matches!(role, "owner" | "manager")
        }
        // F18f: slovník vlastných polí spravuje Vlastník/Správca (rovnako ako
        // slovník štítkov). hodnoty píše ten, kto zapisuje transakcie/účty —
        // Čitateľ nie. Per-účtov povolenia zostávajú TODO (rovnako ako F18c).
        "field_create" | "field_update" | "field_delete" => {
            matches!(role, "owner" | "manager")
        }
        "field_value_set" | "field_value_clear" => {
            matches!(role, "owner" | "manager" | "accountant" | "member")
        }
        // F18h rez 2 (WI 59): slovník plánov spravuje Vlastník/Správca
        // (rovnako ako slovník príjemcov). **Aplikácia termínu** nie je
        // samostatná operácia — je to `txn_create`, ktoré stráža svoj
        // vlastný riadok vyššie; preto tu nie je `plan_apply`.
        "plan_create" | "plan_delete" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 344 (F20.7 G2b, D-178):** spustiť beh upomienok = spravovanie
        // knihy, nie zápis obsahu — hladina Vlastník/Správca ako
        // `expense_*`, `payment_link_*` či `import_preview`. Karta menuje
        // „manažér knihy (Vlastník/Správca)“ a 403 `not_manager`; Účtovník
        // faktúry píše (`invoice_create`), ale o tom, komu sa pripomína
        // dlh, nerozhoduje. Čítanie logu je samostatná cesta cez
        // `require_member` (aj Čitateľ), preto tu nie je `reminders_read`.
        "reminders_run" => matches!(role, "owner" | "manager"),
        // **WI 536 (D-100 OK #6507):** spustiť beh upomienok schvaľovania =
        // rovnaká hladina ako `reminders_run` — spravovanie knihy, nie zápis
        // obsahu (Vlastník/Správca; Účtovník/Člen/Čitateľ 403 `not_manager`).
        // Karta menuje „manažér knihy" a nečlen 404 `book_not_found` stráži
        // `require_member` vnútri `require_manager` (D-36 fail-closed).
        "expense_reminders_run" => matches!(role, "owner" | "manager"),
        // F18j rez 2 (WI 61): rozpočet je knižný plánovací fakt — slovník
        // spravuje Vlastník/Správca (rovnako ako plány, príjemcov, štítky).
        // **Čerpanie** nie je samostatná operácia: `actual` počíta doména
        // rez 1 z `fin_transaction`, ktoré stráža svoj riadok vyššie;
        // preto tu nie je `budget_actual`.
        "budget_set" | "budget_delete" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 262 (F20.1 rez 1):** faktúry zapisuje Vlastník/Správca/
        // **Účtovník** — karta F20.1 dáva faktúry účtovníkovi (je to
        // doklad, nie záznam spotreby), ale **nie Členovi**; Čitateľ nezapíše
        // ani neprečíta-write. Čítanie strážia čítacie cesty cez
        // `require_member` (aj Čitateľ), preto tu nie je `invoice_read`.
        // Zlyhanie rolou nesie `not_member` (nie `not_manager`) — faktúry
        // nie sú spravovanie slovníka, rozhoduje táto matica a
        // `rest_accounts::require_action` (D-37: WS aj REST ten istý kód).
        "invoice_create" | "invoice_update" => {
            matches!(role, "owner" | "manager" | "accountant")
        }
        // **WI 265 (F20.3):** projekty a nákladové strediská zapisuje
        // Vlastník/Správca/**Účtovník** (karta F20.3: matica ako faktúry —
        // projekt je rozpočtový/dokladový rozmer, nie záznam spotreby),
        // **nie Člen**. Čítanie strážia čítacie cesty cez `require_member`
        // (aj Čitateľ), preto tu nie je `project_read`. Zlyhanie rolou
        // nesie `not_member` — `require_action` nepozná project operácie
        // ako manage-op a WS aj REST musia hlásiť ten istý kód (D-37).
        "project_create" | "project_update" => {
            matches!(role, "owner" | "manager" | "accountant")
        }
        // **WI 267 (F20.2 rez 2):** vydavky spravuje Vlastník/Správca (karta:
        // write routes → 403 `not_manager`). Účtovník faktúry zapisuje, ale
        // o vydavku **nerozhoduje** — schvaľovací proces je medzi správcom
        // knihy a zadávateľom; matica to drží na owner|manager. Zlyhanie
        // rolou nesie `not_manager` — `rest_accounts::require_action`
        // poznáva expense operácie ako manage-op (`is_manage_expense_op`),
        // takže WS aj REST hlásia ten istý kód (D-37).
        "expense_create" | "expense_update" | "expense_approve" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 532 (D-100, #6414 — návrh A):** bločky k výdavku stoja na
        // rovnakej hladine ako samotné vydavky (Vlastník/Správca) — add aj
        // trash remove. Brána `expense_attachments::gate` navyše pripúšťa
        // requestera výdavku (add, a remove pred schválením); po schválení
        // odobrať smie **len** manažér (D-100). Zlyhanie rolou nesie
        // `not_manager` — rovnaký kód ako WS aj REST (D-37).
        "expense_attachment_add" | "expense_attachment_remove" => {
            matches!(role, "owner" | "manager")
        }
        // **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy
        // stoja na rovnakej hladine ako `import_commit` — jediný produkčný
        // producent operácie je import MMEX (Vlastník/Správca commit-uje),
        // a undo importu (`import_undo`, tú istú hladinu) maže práve tieto
        // kurzy. Účtovník/Člen/Čitateľ → `not_manager`.
        "book_rate_upsert" => matches!(role, "owner" | "manager"),
        // **WI 276 (F20.4 rez 2, #3365):** prepojenie platby s faktúrou
        // spravuje Vlastník/Správca — **zrkadlo výdavkového ramena**
        // (karta: accountant nesmie; 403 `not_manager` pre accountant/
        // member/reader, nečlen 404 `book_not_found`). `require_action`
        // rozpozná manage-op cez `payment_pairing::is_manage_payment_link_op`.
        "payment_link_create" | "payment_link_unlink" => {
            matches!(role, "owner" | "manager")
        }
        _ => false,
    }
}

/// **Dva režimy tej istej parsacej brány (WI 162, rozhodnutie riaditeľa
/// #1788).**
///
/// Pravidlo, ktoré tento typ drží (platí všeobecne, nie len pre
/// `expected_version`): **log je append-only — čo bolo raz prijaté živou
/// cestou, sa musí vždy prehrať.** Sprísnenie validácie je zmena **vstupu**,
/// nie zmena **histórie**. Uzol nedokáže dokázať opak: logy a archívy na
/// uzloch používateľov nevidíme, takže „takú operáciu sme predsa nikdy
/// neprijali“ nie je overiteľný predpoklad, ale domnienka. Kto replay sprísni,
/// zmení platnú minulosť na poškodenú databázu.
///
/// Preto: každé budúce sprísnenie v [`parse_op_in`] **musí mať Replay
/// vetvu** (alebo sa musí explicitne obísť). Sprísnenie bez Replay vetvy
/// položí minu na budúcu migráciu projekcie — bump `FIN_PROJECTION_VERSION`
/// znamená rebuild, rebuild číta log, a v logu ležia operácie, ktoré v deň
/// svojho vzniku prešli. Test
/// `wi162_replay_prija_hist_op_s_konfliktom_expected_version` je ten, kto
/// takú minu chytí.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMode {
    /// Živý vstup: operácia práve prichádza od klienta (WS `validate_op` /
    /// `pre_append_check`) alebo ju uzol zostavuje z REST dopytu. Tu platí
    /// každé sprísnenie a odmietnutie nič nezapíše (D-37).
    Live,
    /// Replay: operácia sa číta zo **záznamu, ktorý už v logu alebo v
    /// archíve je** (`rebuild_projection`, obnova archívu). Prijímame ju
    /// presne tak, ako sme ju prijali v deň jej vzniku — žiadna nová stráž.
    Replay,
}

/// Parsovacie pravidlá platia rovnako pre WS (`validate_op`) aj pre REST
/// (uzol sám skladá operácie) — jedno miesto, jedna pravda (D-37).
///
/// Toto je **živá** cesta (`ParseMode::Live`). Kto číta existujúci log alebo
/// archív, volá [`parse_op_in`] s [`ParseMode::Replay`] — nie je to preference,
/// je to pravidlo vyššie.
pub fn parse_op(op: &str) -> Result<FinOp, ModuleOpError> {
    parse_op_in(op, ParseMode::Live)
}

/// Jedno telo, dve správanias. Pravidlá **tvaru** (UUID, známy typ, `ts`,
/// `by`, kanonická `amount`, tvar operácie účtu/štítku/príjemcu/poľa) platia
/// v oboch režimoch rovnako: bez nich operácii nerozumieme ani ako záznamu a
/// ich porušenie by znamenalo, že v logu ležia bajty, ktoré nikdy neboli
/// platnou operáciou. **Sprísnenia, ktoré rozhodujú o tom, či *nový* dopyt
/// prejde**, sa rozvetvujú podľa `mode` — na jedinom mieste, aby pravidlá
/// nemohli rozísť (D-37).
pub fn parse_op_in(op: &str, mode: ParseMode) -> Result<FinOp, ModuleOpError> {
    let v: Value = serde_json::from_str(op)
        .map_err(|e| ModuleOpError::new(format!("fin.op: neplatny JSON: {e}")))?;
    let obj = v
        .as_object()
        .ok_or_else(|| ModuleOpError::new("fin.op: ocakavam JSON objekt"))?;
    let str_field = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .ok_or_else(|| ModuleOpError::new(format!("fin.op: chýba reťazec '{k}'")))
    };
    let op_id = str_field("op_id")?;
    if !is_uuid(&op_id) {
        return Err(ModuleOpError::new(
            "fin.op: op_id musi byt UUID v4 (lowercase)",
        ));
    }
    let op_type = str_field("type")?;
    if !OP_TYPES.contains(&op_type.as_str()) {
        return Err(ModuleOpError::new(format!(
            "fin.op: neznamy typ operacie '{op_type}' (len {})",
            OP_TYPES.join(", ")
        )));
    }
    let book_id = str_field("book_id")?;
    if !is_uuid(&book_id) {
        return Err(ModuleOpError::new(
            "fin.op: book_id musi byt UUID (lowercase)",
        ));
    }
    let ts = obj
        .get("ts")
        .and_then(Value::as_i64)
        .filter(|t| *t > 0)
        .ok_or_else(|| ModuleOpError::new("fin.op: ts musi byt kladne unix sekundy"))?;
    let by = str_field("by")?;
    if !is_hex64(&by) {
        return Err(ModuleOpError::new(
            "fin.op: by musi byt hex 64 znakov (account id)",
        ));
    }
    let data = match obj.get("data") {
        Some(Value::Object(m)) => Value::Object(m.clone()),
        None => Value::Object(Map::new()),
        Some(_) => return Err(ModuleOpError::new("fin.op: data musi byt objekt")),
    };
    // **WI 162 rez 2 (rozhodnutie riaditeľa #1730):** `expected_version` sa
    // aplikuje aj z `data`. WI 149 nechal tento kľúč v zozname povolených
    // kľúčov `data` pre `txn_update`, aby WS klient nedostal `unknown_field`
    // — ale brána ho čítala len z obálky, takže klient, kto ho dal do `data`,
    // si myslel, že má optimistic locking, a prepisoval bez kontroly. To je
    // tichá lživosť (D-64).
    //
    // Pravidlo bez precedencie: je-li zadaný v obálke **aj** v `data` a
    // hodnoty sa **líšia**, operáciu odmietame menovaným kódom. Ticho
    // vybrať jednu stranu by bol ten istý druh klamstva, len obrátene.
    // Rovnaké hodnoty alebo len jedna z nich → normálne porovnanie so
    // stavom riadka (to robí `ensure_version` / brána `book_settings_update`,
    // obe čítajú `op.expected_version`, ktoré je tu efektívnou verziou).
    //
    // Robíme to tu, v `parse_op_in`, lebo tvar dopytu rozhoduje o tom, či mu
    // vôbec rozumieme — nie stav knihy. Preto je to 422 a nie 409, a preto
    // to platí rovnako pre WS aj REST (D-37: jedna validácia na jednom
    // mieste). Kód `expected_version_conflict` musí byť v tabuľke
    // `REJECT_CODES` **pred** položkou `expected_version` — jeho hlavička
    // je podslovom tejto správy a `reject()` berie prvý `contains`.
    //
    // **WI 162 (rozhodnutie riaditeľa #1788):** táto stráž rozhoduje o tom,
    // či *nový* dopyt rozumieme, nie o tom, či prehráme záznam, ktorý už
    // v logu je. Preto beží **len** v `ParseMode::Live`. V `ParseMode::Replay`
    // sa `expected_version` berie **len z obálky** a `data.expected_version`
    // sa ignoruje — presne pôvodné správanie pred !78 (obálka vyhráva).
    // Dôvod je pravidlo z dokumentácie [`ParseMode`]: log aj archív musia
    // prijať všetko, čo bolo kedykoľvek prijaté živou cestou.
    let env_version = obj.get("expected_version").and_then(Value::as_i64);
    let data_version = data.get("expected_version").and_then(Value::as_i64);
    let expected_version = match mode {
        // Replay: historický záznam prijímame tak, ako bol prijatý. Žiadna
        // `expected_version_conflict`, `data` sa pri hľadaní verzie nečíta.
        ParseMode::Replay => env_version,
        ParseMode::Live => match (env_version, data_version) {
            (Some(e), Some(d)) if e != d => {
                return Err(ModuleOpError::new(format!(
                    "expected_version_conflict: obalka tvrdi verziu {e}, data tvrdia verziu {d} — operacia nesmie ticho zvolit jednu stranu"
                )))
            }
            (Some(e), _) => Some(e),
            (_, Some(d)) => Some(d),
            (None, None) => None,
        },
    };
    // `amount` je povinnosť **obálky** (D-35): ak ju operácia nesie, musí
    // byť kanonický desatinný text s max 8 desatinnými miestami. Škálu
    // meny kontroluje až stavová brána (potrebuje knihu).
    if let Some(amount) = data.get("amount").and_then(Value::as_str) {
        if !is_canonical_decimal(amount) {
            return Err(ModuleOpError::new(format!(
                "fin.op: amount '{amount}' nie je kanonicky desatiny text"
            )));
        }
        // **WI 433 — strop cifier celej časti, viazaný na `ParseMode::Live`.**
        //
        // **Prečo 29 (odvodené, nie odhadnuté):** peňažný text končí v
        // `finance_dom::rate_from_text` → `Decimal::from_str`. Mantisa
        // `rust_decimal` je **96-bitová**, najväčšie reprezentovateľné číslo je
        // `Decimal::MAX = 79228162514264337593543950335`, a to má **29 cifer**.
        // Celá časť s **viac ako 29 ciframi** sa teda nedá prečítať ani v
        // najvýhodnejšej miere (`rate_from_text` nad ňou vráti
        // `RateParseError::OutOfRange` — merané fixtúrou
        // `rest_plans::row_s_sumou_mimo_rozsahu_domeny_nema_minor_klice_spolu`,
        // ktorá má 36 cifer). Strop je **nezávislý od mierky** na rozdiel od
        // stropu uložiteľnosti: minor units sú i64
        // (`i64::MAX = 9223372036854775807`, 19 cifer) a mierka meny je max 8
        // (D-75), takže pri mierke 8 sa nezmestí už celá časť s viac ako 11
        // ciframi. Týchto 11 SEM nepatrí — pri mierke 2 je 12-ciferná celá
        // časť bežná suma, ktorú doména uloží, a odmietnuť ju by znamenalo
        // zmeniť kontrakt pre legítimne sumy. Uložiteľnosť hlási až
        // `amount_to_minor` pri **konkrétnej** mierke účtu.
        //
        // **Prečo LEN Live (WI 162, rozhodnutie #1788):** *log aj archív musia
        // prijať všetko, čo bolo kedykoľvek prijaté živou cestou*. 30+ ciferná
        // suma v logu je dátový prípad — uzol ju mohol prijať pred touto
        // opravou, a rebuild projekcie aj obnova archívu ju musia prečítať
        // ďalej (čítací pohľad na ňu odpovie `(Null, Null)` bez minor kľúčov,
        // čo je aditivita, nie klamstvo). Ktorékoľvek sprísnenie, ktoré platí
        // aj v `Replay`, preto zlomí rebuild na dátach, ktoré uzol sám vytvoril
        // — a to je presne defekt, ktorý WI 149 ukončil. Live je jediný režim,
        // v ktorom odmietnutie ešte neznamená, že v logu už leží fakt.
        //
        // **Žiadny nový kód:** veta je **textovo totožná** s tvarovou vetvou
        // vyššie. Kód odmietnutia rozhoduje až mapovanie `REJECT_CODES` a to
        // tohto textu neobsahuje žiadnu hlavičku → 422 `rejected` (generická
        // obálka), čo je presne to, čo pinuje
        // `finance_f18d_rest::rest_amount_i64_overflow_pinned_codes`. Abecedu
        // kódov táto karta nemení: či sa má pretečenie stať kódovanou 400, je
        // **otvorená otázka u riaditeľa** (OTÁZKA 716).
        if mode == ParseMode::Live && amount_whole_digits(amount) > 29 {
            return Err(ModuleOpError::new(format!(
                "fin.op: amount '{amount}' nie je kanonicky desatiny text"
            )));
        }
    } else if data.get("amount").is_some() {
        return Err(ModuleOpError::new("fin.op: amount musi byt reťazec"));
    }
    // F18c: tvar operácie účtu/transakcie sa overí tu, teda rovnako pre WS
    // aj REST (D-37). Pravidlá závislé od stavu (existencia, zámok, rola)
    // patria do `pre_append_check`.
    //
    // **WI 170 (rozhodnutie riaditeľa #1788):** režim sa prenáša do
    // tvarových brán. Mení sa jediná vec — stráž **neznámych kľúčov**
    // (`reject_unknown_keys`), ktorá v `ParseMode::Replay` nebeží. WI 149
    // (!75) ju nasadilo spätne: odmietlo aj operácie, ktoré uzol v deň
    // svojho vzniku prijal, a to zlomilo rebuild projekcie aj obnovu
    // archívu (log a archívy na uzloch používateľov nevidíme, takže
    // „takú operáciu sme nikdy neprijali“ nie je overiteľný predpoklad).
    // Pravidlá **tvaru** — povinné polia, UUID, známy typ, kanonická
    // `amount`, formáty — naďalej platia v oboch režimoch rovnako:
    // Replay nie je režim „všetko prejde“, nesmie prijímať bajty, ktoré
    // nikdy neboli operáciou. Rozhodnutie je v `reject_unknown_keys`,
    // nie tu, aby ho nemohol minúť ďalší zoznam kľúčov.
    if accounts::is_account_op(&op_type) {
        accounts::validate_shape(&op_type, &data, mode)?;
    }
    if tags::is_tag_op(&op_type) {
        tags::validate_shape(&op_type, &data, mode)?;
    }
    // F18e rez 1 (WI 124): príjemcovia — tvar tu, stav a rola v `gate_op`.
    if payees::is_payee_op(&op_type) {
        payees::validate_shape(&op_type, &data, mode)?;
    }
    // WI 569 (MYHSN-102): rules — tvar tu, stav a rola v `gate_op`.
    if payee_rules::is_rule_op(&op_type) {
        payee_rules::validate_shape(&op_type, &data, mode)?;
    }
    // F18e rez 1 (WI 56): kategórie — tvar tu, stav a rola v `gate_op`.
    if categories::is_category_op(&op_type) {
        categories::validate_shape(&op_type, &data, mode)?;
    }
    if fields::is_field_op(&op_type) {
        fields::validate_shape(&op_type, &data, mode)?;
    }
    // F18g rez 1 (WI 58): prílohy — tvar tu, stav/rola/kvóta v `gate_op`.
    if attachments::is_attachment_op(&op_type) {
        attachments::validate_shape(&op_type, &data, mode)?;
    }
    // F18h rez 2 (WI 59): plány — tvar tu, stav/rola v `gate_op`. Stráž
    // neznámych kľúčov rešpektuje `ParseMode` (rozhodnutie #1788): replay
    // a restore prijmú historický plán tak, ako bol prijatý.
    if plans::is_plan_op(&op_type) {
        plans::validate_shape(&op_type, &data, mode)?;
    }
    // F18j rez 2 (WI 61): rozpočty — tvar tu, stav/rola v `gate_op`. Stráž
    // neznámych kľúčov rešpektuje `ParseMode` (rozhodnutie #1788): replay
    // a restore prijmú historický rozpočet tak, ako bol prijatý.
    if budgets::is_budget_op(&op_type) {
        budgets::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 262 (F20.1 rez 1):** faktúry — tvar tu, stav a rola v `gate_op`.
    // Stráž neznámych kľúčov rešpektuje `ParseMode` (rozhodnutie #1788):
    // replay a restore prijmú historickú faktúru tak, ako bola prijatá.
    if invoices::is_invoice_op(&op_type) {
        invoices::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 265 (F20.3):** projekty — tvar tu, stav a rola v `gate_op`.
    // Stráž neznámych kľúčov rešpektuje `ParseMode` (rozhodnutie #1788):
    // replay a restore prijmú historický projekt tak, ako bol prijatý.
    if projects::is_project_op(&op_type) {
        projects::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 267 (F20.2 rez 2):** vydavky — tvar tu, stav a rola v `gate_op`.
    // Stráž neznámych kľúčov rešpektuje `ParseMode` (rozhodnutie #1788):
    // replay a restore prijmú historický výdaj tak, ako bol prijatý.
    if expenses::is_expense_op(&op_type) {
        expenses::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 276 (F20.4 rez 2):** prepojenie platby s faktúrou — tvar tu,
    // stav a rola v `gate_op`. Stráž neznámych kľúčov rešpektuje
    // `ParseMode` (rozhodnutie #1788): replay a restore prijmú historické
    // prepojenie tak, ako bolo prijaté.
    if payment_pairing::is_payment_link_op(&op_type) {
        payment_pairing::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 278 (F20.2/F20.6):** nastavenie knihy — tvar tu, rola v `gate_op`.
    // Stráž neznámych kľúčov rešpektuje `ParseMode` (rozhodnutie #1788);
    // zásoba kľúčov a rozsah hodnoty platia v oboch režimoch, lebo typ je
    // nový a žiadna historická operácia tohto typu neexistuje. Validácia
    // volá **ten istý parser** ako čítanie — druhá kópia rozsahu je zakázaná.
    if book_setting::is_book_setting_op(&op_type) {
        book_setting::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 300 (G5e, rozhodnutie #3809):** kompenzácia importu — tvar tu,
    // existencia cieľa a rola v `gate_op`. `ParseMode` rešpektuje aj tu:
    // stráž neznámych kľúčov beží len v Live (rozhodnutie #1788), takže
    // replay ani archív nesmú zlyhať na zázname, ktorý uzol prijal v deň
    // svojho vzniku.
    if op_type == "import_undo" {
        mmex_import::validate_undo_shape(&data, mode)?;
    }
    // **WI 349 (F18k rez 1):** majetok — tvar tu (kódy typu/stavu/politiky
    // **podľa domény**, `value_minor` ako celé číslo, dátumy ISO, mena tým
    // istým pravidlom ako účty), existencia a rola v `gate_op`. `ParseMode`
    // rešpektuje aj táto rodina (rozhodnutie #1788): stráž neznámych kľúčov
    // beží len v Live, replay a archív sa hrajú po starom.
    if assets::is_asset_op(&op_type) {
        assets::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 350 (F18l rez 1 krok 2):** investície — tvar tu (UUID, dátumy
    // ISO, kusy/ceny kanonický TEXT **podľa doménových parserov**, kódy
    // `effect`/`source` z doménových abried, minor units celé čísla),
    // existencia a rola v `gate_op`. Zrkadlo trojvetvového `CHECK`
    // `fin_trade`: povolené kľúče per operácia kopírujú vetvy, aby
    // deformovaný payload nespadol na SQL až pri zápise. `ParseMode`
    // rešpektuje aj táto rodina (rozhodnutie #1788).
    if investments::is_investment_op(&op_type) {
        investments::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 532 (D-100 #6414):** bločky k výdavkom — tvar tu (meno/mime
    // tou istou funkciou ako prílohy transakcií, D-37), stav/rola/kvóta
    // v `gate_op`. `ParseMode` rešpektuje aj táto rodina (rozhodnutie
    // #1788): stráž neznámych kľúčov beží len v Live.
    if expense_attachments::is_expense_attachment_op(&op_type) {
        expense_attachments::validate_shape(&op_type, &data, mode)?;
    }
    // **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy —
    // tvar tu (kanonický TEXT kurz strict parserom domény, kladný; ISO
    // dátum strict parserom; tvar páru), stav/rola/invarianta base v
    // `gate_op`. `ParseMode` rešpektuje aj táto rodina (rozhodnutie
    // #1788): stráž neznámych kľúčov beží len v Live.
    if book_rates::is_book_rate_op(&op_type) {
        book_rates::validate_shape(&op_type, &data, mode)?;
    }
    Ok(FinOp {
        op_id,
        op_type,
        book_id,
        ts,
        by,
        expected_version,
        data,
    })
}

/// UUID v4 lowercase (8-4-4-4-12).
pub(crate) fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    let groups = [8, 4, 4, 4, 12];
    let mut pos = 0usize;
    for (i, g) in groups.iter().enumerate() {
        if i > 0 {
            if b[pos] != b'-' {
                return false;
            }
            pos += 1;
        }
        if !b[pos..pos + g]
            .iter()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return false;
        }
        pos += g;
    }
    true
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Kanonický desatinný text (D-35: nikdy REAL): voliteľné `-`, cifry,
/// voliteľná `.`, max 8 desatinných miest, žiadny exponent, žiadne
/// vedľajšie nuly na začiatku celého čísla.
///
/// **WI 433: táto stráž zámerne NEOMEDZUJE dĺžku čísla.** Nie je to zabudnutý
/// strop — je to pravidlo, a drží ho test
/// `rest_plans::row_s_sumou_mimo_rozsahu_domeny_nema_minor_klice_spolu`,
/// ktorého premise je **zmerané meranie**: „`is_canonical_decimal` nemá strop
/// na dĺžku čísla, doména áno — 36-miestna suma padne na `OutOfRange`".
///
/// Dôvod, prečo sem žiadny strop nesmie zasiahnuť: stráž sumy v
/// `parse_op_in` **nie je viazaná na `ParseMode`** a pravidlo WI 162
/// (rozhodnutie #1788, vyššie pri `ParseMode`; rovnaká veta v `accounts.rs`)
/// znie — *log aj archív musia prijať všetko, čo bolo kedykoľvek prijaté živou
/// cestou*. Strop vložený sem by teda zlomil rebuild projekcie aj obnovu
/// archívu na zázname, ktorý uzol prijal skôr, než sprísnenie existovalo. To
/// je horšia chyba než tá, ktorú WI 433 opravuje. Strop cifier preto sídli v
/// `parse_op_in` a je viazaný na `ParseMode::Live` — jediný režim, v ktorom
/// odmietnutie ešte neznamená, že v logu už leží fakt.
fn is_canonical_decimal(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match digits.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (digits, None),
    };
    if int.is_empty() || !int.bytes().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if int.len() > 1 && int.starts_with('0') {
        return false;
    }
    if let Some(f) = frac {
        if f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit()) {
            return false;
        }
        if f.len() > 8 {
            return false;
        }
    }
    true
}

/// Počet cifer **celej** časti sumy (bez znamienka, bez desatinnej časti).
///
/// Volá sa **len po** `is_canonical_decimal`, takže reťazec má zaručený
/// tvar `-?\d+(\.\d{1,8})?` — žiadny exponent, žiadna vedľajšia nula,
/// žiadna prázdna celá časť. Funkcia preto nič nevaliduje a nesmie sa
/// použiť ako validácia; je to len mierka pre strop cifier v
/// `parse_op_in` (WI 433).
fn amount_whole_digits(amount: &str) -> usize {
    let digits = amount.strip_prefix('-').unwrap_or(amount);
    digits.split('.').next().unwrap_or(digits).len()
}

/// Škála známych ISO 4217 mien (D-35: i64 v najmenšej jednotke).
/// Neznámy 3-písmenový kód je „vlastná“ mena — škálu musí deklarovať
/// operácia (`currency_scale`, max 8). **WI 275 (D-75):** bez deklarácie
/// sa škála **nedomýšľa** — operácia padá na `currency_scale_unknown`.
/// (Pred WI 275 tu bol tichý default 2, čo je presne to, čo D-75 zakazuje:
/// unknown code dostal číslo, ktoré nikto nevyslovil.)
fn iso_currency_scale(code: &str) -> Option<u8> {
    match code {
        "JPY" => Some(0),
        "BHD" | "KWD" | "OMR" | "TND" | "JOD" => Some(3),
        "EUR" | "USD" | "GBP" | "CZK" | "PLN" | "HUF" | "RON" | "HRK" | "SEK" | "NOK" | "DKK"
        | "CHF" | "AUD" | "CAD" => Some(2),
        _ => None,
    }
}

fn is_currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|c| c.is_ascii_uppercase())
}

/// Vyrieši škálu meny: známa ISO mena má fixnú škálu (explicitný
/// `currency_scale` s inou hodnotou = conflict), vlastná mena ju musí
/// niesť (max 8, D-35).
///
/// **WI 275 (D-75) — neznámy kód bez deklarácie sa nesmie domýšľať.**
/// Pred touto kartou vrátila vetva `(None, None)` tichú `2`. To je presne
/// ten defekt, ktorého sa D-75 drží: `2` nie je fakt o mene, je to číslo
/// vymyslené resolverom. Mena mimo tabuľky `iso_currency_scale` môže mať
/// škálu 0 (celočíselná), 4 (CLF) aj 8 (BTC — legal per CHECK v
/// `fin_currency`) a akákoľvek z nich zamenená za 2 **zmení hodnotu**
/// sumy, o ktorú sa operácia opiera. Karta WI 275 (D-159) preto menuje
/// chybu: `currency_scale_unknown`. Dvojka zostáva len tam, kde je faktom
/// — v tabuľke registrovaných ISO mien so škálou 2 (EUR, USD, …).
///
/// Volajúci, ktorý potrebuje **historickú akceptáciu** záznamu už ležiaceho
/// v logu (replay, rebuild), siahne po [`resolve_currency_scale_accepted`]
/// — nie po tejto funkcii. Práve táto funkcia je živá cesta: nová operácia
/// bez deklarovanej škály v nej zomiera hlasno (D-64).
fn resolve_currency_scale(currency: &str, declared: Option<u8>) -> Result<u8, &'static str> {
    if !is_currency(currency) {
        return Err("currency musí byť 3 veľké písmená (ISO 4217 alebo vlastná)");
    }
    let iso = iso_currency_scale(currency);
    match (iso, declared) {
        (Some(s), Some(d)) if s != d => Err("currency_scale nesedi s ISO 4217 skolou meny"),
        (Some(s), _) => Ok(s),
        (None, Some(d)) if d <= 8 => Ok(d),
        (None, Some(_)) => Err("currency_scale pre vlastnu menu je 0..=8"),
        (None, None) => Err(
            "currency_scale_unknown: vlastna mena musi niesť deklarovany currency_scale (0..=8); \
             D-75 zakazuje domyslat skalu neznamemu kodu",
        ),
    }
}

/// Škála, s ktorou sa **pred WI 275** aplikovali operácie s neznámou menou
/// bez deklarácie. Nie je to pravidlo resolvera — je to parameter
/// historickej akceptácie, menovaný preto, lebo anonymné `2` v kóde je
/// presne ten tvar, ktorý sa WI 275 snaží vymýtiť.
const LEGACY_UNDECLARED_SCALE_REPLAY: u8 = 2;

/// **Historická akceptácia (Replay / apply cesty), WI 275.**
///
/// Pravidlo `ParseMode` (rozhodnutie #1788): *log aj archív musia prijať
/// všetko, čo bolo kedykoľvek prijaté živou cestou*. Operácie s neznámou
/// menou bez `currency_scale` boli pred WI 275 živou cestou prijímané a
/// aplikované so škálou 2 — na uzloch používateľov môžu ležať v logoch.
/// Sprísniť **apply** by znamenalo, že rebuild tychto logov buď spadne,
/// alebo sa rozíde s živou projekciou (checksum sa zmení) — oboje je presne
/// defekt, ktorý riešil WI 149 (retrospektívna prísnosť rozbitá rebuild +
/// obnovu z archívu, logy na uzloch používateľov nie sú dosiahnuteľné).
/// Taká zmena by vyžadovala bump `FIN_PROJECTION_VERSION`, a karta WI 275
/// bump zakazuje.
///
/// Preto sa tichá defaultka presúva z resolvera sem: explicitne pomenovaná,
/// dostupná **len** replay/apply vetvám. Nová operácia sa sem bez
/// deklarácie nikdy nedostane — živá brána (`validate_shape` Live, `gate`,
/// `pre_append_check`, REST validácia) ju odmietne s
/// `currency_scale_unknown` skôr, než sa appendne.
fn resolve_currency_scale_accepted(
    currency: &str,
    declared: Option<u8>,
) -> Result<u8, &'static str> {
    if !is_currency(currency) {
        return Err("currency musí byť 3 veľké písmená (ISO 4217 alebo vlastná)");
    }
    let iso = iso_currency_scale(currency);
    match (iso, declared) {
        (Some(s), Some(d)) if s != d => Err("currency_scale nesedi s ISO 4217 skolou meny"),
        (Some(s), _) => Ok(s),
        (None, Some(d)) if d <= 8 => Ok(d),
        (None, Some(_)) => Err("currency_scale pre vlastnu menu je 0..=8"),
        // historická vetva: presne to, čo aplikovala živá cesta pred WI 275
        (None, None) => Ok(LEGACY_UNDECLARED_SCALE_REPLAY),
    }
}

/// Kontrola sumy voči škále meny (D-35): `currency_scale` Reject dôvod.
fn check_amount_scale(amount: &str, scale: u8) -> Result<(), ModuleOpError> {
    let frac = amount.split_once('.').map(|(_, f)| f).unwrap_or("");
    if frac.len() > scale as usize {
        return Err(ModuleOpError::new(format!(
            "currency_scale: suma ma {n} desatinnych, meny {scale}",
            n = frac.len()
        )));
    }
    // i64 v najmenšej jednotke (D-35): kontrola priechodnosti do i64
    let neg = amount.starts_with('-');
    let digits = amount.trim_start_matches('-');
    let (int, frac_d) = digits.split_once('.').unwrap_or((digits, ""));
    let padded = format!("{}{:0<width$}", int, frac_d, width = scale as usize);
    let minor: i128 = padded
        .parse()
        .map_err(|_| ModuleOpError::new("currency_scale: suma je mimo rozsahu, ktorý táto mena pripúšťa"))?;
    let minor = if neg { -minor } else { minor };
    if !(-i64::MAX as i128..=i64::MAX as i128).contains(&minor) {
        return Err(ModuleOpError::new(
            "currency_scale: suma je mimo rozsahu, ktorý táto mena pripúšťa",
        ));
    }
    Ok(())
}

/// **D-75:** kanonický tvar peňažného vstupu = **presne `scale` desatinných
/// miest**. Platí pri **prijatí od klienta** (REST aj WS), nie pri replayi
/// logu — tam zostáva tolerantný [`amount_to_minor`], aby staré operácie na
/// dev uzle prešli a kontrolný súčet sa nerojídil.
///
/// Dôvod: jednotková chyba (`"1000"` myslené ako 10,00 €) bola doposiaľ
/// **tichá a stonásobná**. Kanonický tvar z nej robí hlasnú 400
/// `amount_format`. Pri škále 0 (JPY) sa desatinná časť nepripúšťa vôbec,
/// takže minor = major a pomýliť sa dá len veľkosťou sumy, nie jednotkou.
///
/// **Dve vrstvy, dva kódy — a prečo:** `validate_shape` (`is_canonical_decimal`)
/// odmieta to, čo nie je desatinné číslo vôbec (`"1e3"`, `"12."`, `".50"`,
/// `"010.30"`, čiarka) ako 422 `rejected`. Táto funkcia rieši to, čo
/// **desatinné číslo je, ale sedí zle ku škále** (`"1000"`, `"10"`, `"10.5"`,
/// `"10.005"`) — 400 `amount_format`. Hranica je zámerne zachovaná: 422 je
/// zmluva, ktorú už preveril review, a znamená „toto nie je suma“; 400
/// `amount_format` znamená „suma je, ale zadaj ju v kanonickom tvare“.
/// Pravidlá tvaru tu preto **zopakujeme** (začiatočná nula, `+`), aby
/// volanie mimo `validate_shape` nemohlo pustiť voľnejší vstup.
fn check_amount_canonical(amount: &str, scale: u8) -> Result<(), ModuleOpError> {
    let bad = || {
        ModuleOpError::new(format!(
            "amount_format: suma „{amount}“ musí mať presne {scale} desatinných miest (škála meny)"
        ))
    };
    if amount.starts_with('+') {
        return Err(bad());
    }
    let body = amount.strip_prefix('-').unwrap_or(amount);
    if body.is_empty() {
        return Err(bad());
    }
    if scale == 0 {
        // Škála 0: žiadny posun. Desatinná čiarka by znamenala zlomok
        // najmenšej jednotky, ktorý neexistuje.
        if !body.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        if body.len() > 1 && body.starts_with('0') {
            return Err(bad());
        }
        Ok(())
    } else {
        match body.split_once('.') {
            Some((int, frac))
                if !int.is_empty()
                    && int.bytes().all(|c| c.is_ascii_digit())
                    && !(int.len() > 1 && int.starts_with('0'))
                    && frac.len() == scale as usize
                    && frac.bytes().all(|c| c.is_ascii_digit()) =>
            {
                Ok(())
            }
            // `"12."`, `"10"`, `"10.5"`, `"10.005"`, `"1.2.3"`, `".50"` — všetky sem.
            _ => Err(bad()),
        }
    }
}

/// Deterministické UUID kategórie z `book_id` + názvu (blake3, žiadne
/// náhody — rebuild musí dostať tie isté id).
fn category_uuid(book_id: &str, name: &str) -> String {
    let digest = blake3::hash(format!("{book_id}\x1f{name}").as_bytes());
    let b = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&b[..16]);
    u[6] = (u[6] & 0x0f) | 0x50; // version 5 (menovane derivovane)
    u[8] = (u[8] & 0x3f) | 0x80;
    format_uuid(&u)
}

pub(crate) fn format_uuid(b: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

/// UUID v4 z OS RNG (id kníh a operácií, ktoré skladá uzol).
pub(crate) fn uuid_v4() -> String {
    let raw = crate::auth::random_32();
    let mut b = [0u8; 16];
    b.copy_from_slice(&raw[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid(&b)
}

// --- šablóny a preddefinované kategórie -----------------------------------

const TEMPLATES: [&str; 3] = ["empty", "family", "business"];
const LANGS: [&str; 3] = ["sk", "en", "de"];

/// Preddefinované kategórie šablóny (názov, druh) v jazyku `lang`.
/// Druh: `income` (príjem) / `expense` (výdaj) — rovnako ako MMEX.
fn template_categories(template: &str, lang: &str) -> Vec<(&'static str, &'static str)> {
    let table: &[(&str, &str, &str, &str)] = match template {
        "family" => &[
            ("Príjem", "Einkommen", "Income", "income"),
            ("Bývanie", "Wohnen", "Housing", "expense"),
            ("Služby", "Versorgung", "Utilities", "expense"),
            ("Jedlo", "Essen", "Food", "expense"),
            ("Doprava", "Verkehr", "Transport", "expense"),
            ("Zdravie", "Gesundheit", "Health", "expense"),
            ("Voľný čas", "Freizeit", "Leisure", "expense"),
            ("Vzdelávanie", "Bildung", "Education", "expense"),
            ("Sporenie", "Sparen", "Savings", "expense"),
            ("Ostatné", "Sonstiges", "Other", "expense"),
        ],
        "business" => &[
            ("Tržby", "Erlöse", "Revenue", "income"),
            ("Náklady", "Aufwendungen", "Expenses", "expense"),
            ("Mzdy", "Gehälter", "Salaries", "expense"),
            ("Dane", "Steuern", "Taxes", "expense"),
            ("Vybavenie", "Ausstattung", "Equipment", "expense"),
            ("Marketing", "Marketing", "Marketing", "expense"),
            ("Cestovné", "Reisekosten", "Travel", "expense"),
            ("Financie", "Finanzen", "Finance", "expense"),
            ("Ostatné", "Sonstiges", "Other", "expense"),
        ],
        _ => &[],
    };
    let idx = match lang {
        "en" => 2,
        "de" => 1,
        _ => 0,
    };
    table
        .iter()
        .map(|(sk, de, en, kind)| {
            let name = match idx {
                2 => en,
                1 => de,
                _ => sk,
            };
            (*name, *kind)
        })
        .collect()
}

/// Kategórie ako JSON pole pre `op.data` (id derivované z `book_id`+názov).
fn categories_json(template: &str, lang: &str, book_id: &str) -> Vec<Value> {
    template_categories(template, lang)
        .into_iter()
        .map(|(name, kind)| {
            json!({ "id": category_uuid(book_id, name), "name": name, "kind": kind })
        })
        .collect()
}

// --- defaulty nastavení knihy ---------------------------------------------

struct Settings {
    currency: String,
    currency_scale: u8,
    fiscal_year_start_day: u32,
    fiscal_year_start_month: u32,
    date_format: &'static str,
    category_separator: String,
    default_txn_status: &'static str,
    trash_retention_days: u32,
}

impl Settings {
    fn defaults() -> Self {
        Self {
            currency: "EUR".into(),
            currency_scale: 2,
            fiscal_year_start_day: 1,
            fiscal_year_start_month: 1,
            date_format: "YYYY-MM-DD",
            category_separator: ":".into(),
            default_txn_status: "unreconciled",
            trash_retention_days: 30,
        }
    }

    /// **WI 275 (D-75):** `mode` rozhoduje, ktorá vetva resolvera sa použije.
    /// `Live` = nová operácia: neznáma mena bez `currency_scale` padá na
    /// `currency_scale_unknown`. `Replay` = aplikácia záznamu z logu/archívu:
    /// historická akceptácia (`resolve_currency_scale_accepted`), inak by
    /// rebuild logov založených pred WI 275 spadol alebo sa rozišiel s
    /// živou projekciou (pravidlo #1788, poučenie z WI 149).
    fn from_data(data: &Value, mode: ParseMode) -> Result<Settings, &'static str> {
        let base = Settings::defaults();
        let s = |key: &str, default: &str| -> Result<String, &'static str> {
            match data.get(key) {
                None | Some(Value::Null) => Ok(default.to_string()),
                Some(Value::String(v)) if !v.is_empty() => Ok(v.clone()),
                Some(_) => Err("nastavenie musi byt retazec"),
            }
        };
        let n = |key: &str, default: u32, min: u32, max: u32| -> Result<u32, &'static str> {
            match data.get(key) {
                None | Some(Value::Null) => Ok(default),
                Some(Value::Number(v)) => v
                    .as_u64()
                    .filter(|x| (min as u64..=max as u64).contains(x))
                    .map(|x| x as u32)
                    .ok_or("ciselne nastavenie je mimo rozsah"),
                Some(_) => Err("nastavenie musi byt cislo"),
            }
        };
        let mut out = Settings {
            currency: s("currency", base.currency.as_str())?,
            currency_scale: 0,
            fiscal_year_start_day: n("fiscal_year_start_day", 1, 1, 31)?,
            fiscal_year_start_month: n("fiscal_year_start_month", 1, 1, 12)?,
            date_format: "YYYY-MM-DD",
            category_separator: s("category_separator", base.category_separator.as_str())?,
            default_txn_status: "unreconciled",
            trash_retention_days: n("trash_retention_days", 30, 0, 3650)?,
        };
        if out.category_separator.chars().count() > 4 {
            return Err("category_separator je max 4 znaky");
        }
        out.date_format = match s("date_format", base.date_format)?.as_str() {
            "YYYY-MM-DD" => "YYYY-MM-DD",
            "DD.MM.YYYY" => "DD.MM.YYYY",
            "DD/MM/YYYY" => "DD/MM/YYYY",
            "MM/DD/YYYY" => "MM/DD/YYYY",
            _ => return Err("date_format je nepoznaný"),
        };
        out.default_txn_status = match s("default_txn_status", base.default_txn_status)?.as_str() {
            "unreconciled" => "unreconciled",
            "reconciled" => "reconciled",
            _ => return Err("default_txn_status je nepoznany"),
        };
        out.currency_scale = match mode {
            ParseMode::Live => resolve_currency_scale(
                &out.currency,
                data.get("currency_scale")
                    .and_then(Value::as_u64)
                    .map(|x| x as u8),
            )?,
            ParseMode::Replay => resolve_currency_scale_accepted(
                &out.currency,
                data.get("currency_scale")
                    .and_then(Value::as_u64)
                    .map(|x| x as u8),
            )?,
        };
        Ok(out)
    }

    fn json(&self) -> Value {
        json!({
            "currency": self.currency,
            "currency_scale": self.currency_scale,
            "fiscal_year_start_day": self.fiscal_year_start_day,
            "fiscal_year_start_month": self.fiscal_year_start_month,
            "date_format": self.date_format,
            "category_separator": self.category_separator,
            "default_txn_status": self.default_txn_status,
            "trash_retention_days": self.trash_retention_days,
        })
    }
}

// --- čítanie projekcie -----------------------------------------------------

pub(crate) fn book_row(conn: &Connection, book_id: &str) -> Result<Option<Value>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT name, template, currency, currency_scale, fiscal_year_start_day, \
                fiscal_year_start_month, date_format, category_separator, default_txn_status, \
                trash_retention_days, created_at, created_by, version \
         FROM fin_book WHERE book_id = ?1",
    )?;
    let mut rows = stmt.query(params![book_id])?;
    match rows.next()? {
        None => Ok(None),
        Some(row) => Ok(Some(json!({
            "book_id": book_id,
            "name": row.get::<_, String>(0)?,
            "template": row.get::<_, String>(1)?,
            "currency": row.get::<_, String>(2)?,
            "currency_scale": row.get::<_, i64>(3)?,
            "fiscal_year_start_day": row.get::<_, i64>(4)?,
            "fiscal_year_start_month": row.get::<_, i64>(5)?,
            "date_format": row.get::<_, String>(6)?,
            "category_separator": row.get::<_, String>(7)?,
            "default_txn_status": row.get::<_, String>(8)?,
            "trash_retention_days": row.get::<_, i64>(9)?,
            "created_at": row.get::<_, i64>(10)?,
            "created_by": row.get::<_, String>(11)?,
            "version": row.get::<_, i64>(12)?,
        }))),
    }
}

fn categories_rows(conn: &Connection, book_id: &str) -> Result<Vec<Value>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT category_id, name, kind FROM fin_category WHERE book_id = ?1 ORDER BY category_id",
    )?;
    let rows = stmt.query_map(params![book_id], |row| {
        Ok(json!({
            "id": row.get::<_, String>(0)?,
            "name": row.get::<_, String>(1)?,
            "kind": row.get::<_, String>(2)?,
        }))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Meta projekcie: `(projection_version, checksum, checksum_version)`.
///
/// `checksum` je **cache**, nie záväzný údaj: platí len vtedy, keď
/// `checksum_version == projection_version` (D-59). Po zápise je `checksum`
/// prázdny reťazec a `checksum_version` nulový, teda cache je neplatná.
/// Skutočnú hodnotu vracia [`book_checksum`], ktoré ju dopočíta a uloží.
pub(crate) fn projection_meta(
    conn: &Connection,
    book_id: &str,
) -> Result<Option<(i64, String, i64)>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT projection_version, checksum, checksum_version \
             FROM fin_projection_meta WHERE book_id = ?1",
            params![book_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .ok())
}

pub(crate) fn book_channel_id(conn: &Connection, book_id: &str) -> Result<Option<[u8; 32]>, StoreError> {
    let raw: Option<Vec<u8>> = conn
        .query_row(
            "SELECT id FROM channels WHERE name = ?1",
            params![format!("{LEDGER_PREFIX}{book_id}")],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .ok();
    Ok(raw.filter(|b| b.len() == 32).map(|b| {
        let mut a = [0u8; 32];
        a.copy_from_slice(&b);
        a
    }))
}

fn member_role(
    conn: &Connection,
    book_id: &str,
    account_hex: &str,
) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT role FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
            params![book_id, account_hex],
            |row| row.get::<_, String>(0),
        )
        .ok())
}

/// **WI 539 (D-100 OK #6508):** `valid_until` (epoch ms) člena v knihe.
/// `None` znamená „bez časového obmedzenia“ — a to buď lebo účet nie je
/// člen (to až rolová brána per typ opyu hlási `not_member`), alebo
/// lebo legacy riadok má `NULL` (= natrvalo, spätná kompatibilita
/// starých opov bez poľa).
fn member_valid_until(
    conn: &Connection,
    book_id: &str,
    account_hex: &str,
) -> Result<Option<i64>, StoreError> {
    // `.ok().flatten()`: bez riadku aj s `NULL` dostane volajúci `None`
    // („bez obmedzenia"); `Some(vu)` nesie len skutočný časový konec.
    Ok(conn
        .query_row(
            "SELECT valid_until FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
            params![book_id, account_hex],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten())
}

/// **WI 539 (D-64) — sémantika expirácie, zdokumentaná rozhodnutie
/// riaditeľa #6508:** `valid_until` je **exkluzívny koniec** (epoch ms):
/// prístup platí kým `now_ms < valid_until` a **končí presne v čase
/// `valid_until`** — teda `now_ms >= valid_until` už je `access_expired`
/// (nie „ešte platí o jeden tick“). Hranica meria test
/// `wi539_semantika_hranice_expiracie` (presne `now == valid_until`).
///
/// Predikát je **čistá funkcia** — doména nevidí hodiny, referenčný čas
/// (`now_ms`) je parameter kam volania (brána v REST/WS vrstve volá
/// [`now_millis`]).
pub fn is_access_expired(valid_until: i64, now_ms: i64) -> bool {
    now_ms >= valid_until
}

/// Referenčný čas brán (WS `pre_append_check`, REST `member_of`,
/// `gate_op`) v **epoch ms** — integer, nie f64 (D-68: na čas nepatría
/// desatinné miesta).
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// **Kontrolný súčet projekcie — počítaný lenivo a cacheovaný (D-59, variant A).**
///
/// Verejné rozhranie ostáva rovnaké: volajúci dostane súčet. Rozdiel je, že
/// sa nerát pri každej operácii. Ak cache v `fin_projection_meta` sedí
/// (`checksum_version == projection_version`), vráti sa uložená hodnota;
/// inak sa dopočíta a uloží. Výsledok je stále **čistá funkcia logu** (D-35) —
/// cache mení len to, koľkokrát sa počíta, nie to, čo sa spočíta.
///
/// Cache sa zapisuje do rovnakého spojenia, z ktorého sa čítalo. `read_conn`
/// je v tomto kóde vždy write-otvorené spojenie modulu; keby niekto podstrčil
/// read-only spojenie, `UPDATE` zlyhá a chyba je počuteľná — nie tichá.
pub fn book_checksum(conn: &Connection, book_id: &str) -> Result<String, StoreError> {
    if let Some((version, cached, cached_at)) = projection_meta(conn, book_id)? {
        if cached_at == version && !cached.is_empty() {
            return Ok(cached);
        }
    }
    let checksum = compute_book_checksum(conn, book_id)?;
    conn.execute(
        "UPDATE fin_projection_meta \
         SET checksum = ?2, checksum_version = projection_version \
         WHERE book_id = ?1",
        params![book_id, checksum],
    )?;
    Ok(checksum)
}

// **D-92: počítadlo skutočných výpočtov súčtu (iba v testovom buildu).**
//
// D-59 zakazuje počítať súčet pri zápise. Pôvodný test to meral časovo
// (`last <= first * 1.6`) a na šume runnera zlyhával, pričom tvrdé tvrdenie
// o asymptotike tým stratilo cenu. D-92 nariaďuje tvrdé tvrdenie o **počte
// volaní** a časy iba vypísať. Počítadlo je `cfg(test)`, takže produkčný build
// nenosí žiadnu režiu, a je **thread-local**, lebo unit testy tohto modulu
// bežia vo viacerých vláknach naraz — globálne počítadlo by miešalo volania
// z iných testov a delta by nebola dôkaz. (Komentár je zámerne `//`, nie
// dokumentačný: `thread_local!` makro dokument neberie a clippy by ho hlásil
// ako nepoužitý.)
#[cfg(test)]
thread_local! {
    static CHECKSUM_COMPUTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Zapíše jedno skutočné spočítanie projekcie (vid [`compute_book_checksum`]).
#[cfg(test)]
fn note_checksum_compute() {
    CHECKSUM_COMPUTES.with(|c| c.set(c.get() + 1));
}

/// Koľkokrát bol súčet v tomto vlákne spočítaný — východisková hodnota pre
/// porovnanie pred a po dávke zápisov.
#[cfg(test)]
fn checksum_computes() -> usize {
    CHECKSUM_COMPUTES.with(|c| c.get())
}

/// **Kanonicke SHA… nie — BLAKE3** (D-25: hash uzla je BLAKE3) z radov
/// projekcie knihy. Deterministicky: tabulky v pevnom poradi, riadky
/// zoradene podla kluca, stlpce spojene `\x1f`, riadky `\x1e`.
///
/// Toto je **bez cache** — volá ho [`book_checksum`] pri prieniku a testy,
/// ktoré chcú vidieť čistý výpočet. Definícia súčtu je jediná: zmena tu mení
/// význam `FIN_PROJECTION_VERSION`.
fn compute_book_checksum(conn: &Connection, book_id: &str) -> Result<String, StoreError> {
    #[cfg(test)]
    note_checksum_compute();
    let mut h = blake3::Hasher::new();
    h.update(b"myhsn-fin-projection-v1\n");
    let mut buf = String::new();
    let mut feed = |label: &str, sql: &str, ncols: usize| -> Result<(), StoreError> {
        h.update(label.as_bytes());
        h.update(b"\n");
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query(params![book_id])?;
        while let Some(row) = rows.next()? {
            buf.clear();
            for i in 0..ncols {
                match row.get_ref(i)? {
                    ValueRef::Null => buf.push('~'),
                    ValueRef::Integer(v) => buf.push_str(&v.to_string()),
                    ValueRef::Real(v) => buf.push_str(&v.to_string()),
                    ValueRef::Text(t) => buf.push_str(&String::from_utf8_lossy(t)),
                    ValueRef::Blob(b) => buf.push_str(&to_hex(b)),
                }
                buf.push('\x1f');
            }
            h.update(buf.as_bytes());
            h.update(b"\x1e");
        }
        Ok(())
    };
    feed(
        "fin_book",
        "SELECT name, template, currency, currency_scale, fiscal_year_start_day, \
                fiscal_year_start_month, date_format, category_separator, default_txn_status, \
                trash_retention_days, created_at, created_by, version \
         FROM fin_book WHERE book_id = ?1 ORDER BY book_id",
        13,
    )?;
    feed(
        "fin_category",
        // WI 56: stĺpce stromu patria do súčtu — súčet, ktorý by o ceste
        // nič netvrdil, by po rebuildu tvrdil rovnakú hodnotu pre knihu s
        // iným stromom kategórií. Bump `FIN_PROJECTION_VERSION` 8 -> 9.
        // WI 125: `trashed_on` patrí do súčtu — súčet, ktorý by o koši
        // nič netvrdil, by po rebuildu dal rovnakú hodnotu pre knihu,
        // kde je kategória v koši, aj pre knihu, kde nie je. Bump
        // `FIN_PROJECTION_VERSION` 11 -> 12 (D-35: rebuild, nie prepis).
        "SELECT category_id, name, kind, parent_id, path, depth, trashed_on \
         FROM fin_category WHERE book_id = ?1 ORDER BY category_id",
        7,
    )?;
    feed(
        "fin_member",
        "SELECT public_key_hex, role FROM fin_member WHERE book_id = ?1 ORDER BY public_key_hex",
        2,
    )?;
    // F18c: účty a transakcie patria do súčtu — inak by rebuild knihy s účtmi
    // dal súčet, ktorý nič netvrdí o ich obsahu. Poradie feedov je súčasťou
    // definície súčtu, preto je pevne dané tu (nie v dcérskom module).
    accounts::checksum_feed(&mut feed)?;
    // F18e: štítky sú súčasťou obsahu knihy — rebuild, ktorý by o nich
    // nič netvrdil, by dal rovnaký súčet pre knihu so štítkami aj bez nich.
    tags::checksum_feed(&mut feed)?;
    // F18e rez 1 (WI 124): príjemcovia sú súčasťou obsahu knihy — rebuild,
    // ktorý by o nich nič netvrdil, by dal rovnaký súčet pre knihu s
    // príjemcami aj bez nich.
    payees::checksum_feed(&mut feed)?;
    // F18d rez 1: splity sú peniaze — súčet, ktorý o nich nič netvrdí, by
    // bol rovnaký pre knihu s rozdelením aj bez neho. Zmena definície súčtu
    // znamená bump `FIN_PROJECTION_VERSION` (cache starých súčtov je zlý).
    splits::checksum_feed(&mut feed)?;
    // F18f: definície aj hodnoty patria do obsahu knihy — rebuild, ktorý by
    // o nich nič netvrdil, by dal rovnaký súčet pre knihu s vlastnými poľami
    // aj bez nich. Feed hashuje aj label prázdnej tabuľky, preto bump
    // `FIN_PROJECTION_VERSION` (pozri jej dokumentáciu).
    fields::checksum_feed(&mut feed)?;
    // F18f: definície aj hodnoty patria do obsahu knihy — rebuild, ktorý
    // by o nich nič netvrdil, by dal rovnaký súčet pre knihu s vlastnými
    // poliami aj bez nich.
    // F18g rez 1 (WI 58): prílohy sú obsah knihy — rebuild, ktorý by o nich
    // nič netvrdil, by dal rovnaký súčet pre knihu s prílohami aj bez nich.
    // Feed hashuje aj label prázdnej tabuľky → bump `FIN_PROJECTION_VERSION`
    // 9 -> 10 (cache starých súčtov je zlý).
    attachments::checksum_feed(&mut feed)?;
    // **WI 262 (F20.1 rez 1):** faktúry a ich položky sú obsah knihy —
    // rebuild, ktorý by o nich nič netvrdil, by dal rovnaký súčet pre knihu
    // s faktúrami aj bez nich (rovnaký defekt, ktorý meria
    // `wi124_rebuild_z_logu_zahrna_prijemcov`). Feed hashuje aj label
    // prázdnej tabuľky → bump `FIN_PROJECTION_VERSION` 12 -> 13 (cache
    // starých súčtov je zlý; D-35: rebuild = recompute, nie prepis dát).
    invoices::checksum_feed(&mut feed)?;
    // **WI 267 (F20.2 rez 2):** vydavky a ich rozhodnutia sú obsah knihy —
    // rebuild, ktorý by o nich nič netvrdil, by dal rovnaký súčet pre knihu
    // s vydavkami aj bez nich. Feed hashuje aj label prázdnej tabuľky →
    // bump `FIN_PROJECTION_VERSION` 13 -> 14 (cache starých súčtov je zlý;
    // D-35: rebuild = recompute, nie prepis dát). `fin_setting` v feede
    // nie je — je to konfigurácia, nie obsah (D-35/D-59); z logu obnoviteľná
    // je a rebuild ju preto mažie (WI 372, #5799).
    expenses::checksum_feed(&mut feed)?;
    // **WI 276 (F20.4 rez 2):** nohy prepojenia faktúr s platbami sú obsah
    // knihy — rebuild, ktorý by o nich nič netvrdil, by dal rovnaký súčet
    // pre knihu s prepojeniami aj bez nich. Feed hashuje aj label prázdnej
    // tabuľky → bump `FIN_PROJECTION_VERSION` 14 -> 15 (cache starých
    // súčtov je zlý; D-35: rebuild = recompute, nie prepis dát).
    payment_pairing::checksum_feed(&mut feed)?;
    // **WI 349 (F18k rez 1):** majetok je op-logom písaný obsah knihy
    // (`asset_*` aplikuje `apply_op`) — rebuild, ktorý by o ňom mlčal, by
    // dal rovnaký súčet pre knihu s imanim aj bez neho (defekt meria
    // `wi124_rebuild_z_logu_zahrna_prijemcov`). Feed hashuje aj label
    // prázdnej tabuľky → bump `FIN_PROJECTION_VERSION` 15 -> 16 (cache
    // starých súčtov je zlý; D-35: rebuild = recompute, nie prepis dát).
    // `trashed_at` je vo feede zámerne — mäkké zmazanie mení obsah.
    assets::checksum_feed(&mut feed)?;
    // **WI 350 (F18l rez 1, krok 1):** akcie, obchody a ceny sú obsah knihy,
    // ktorý bude písaný `apply_op` (opy doplní druhý rez karty) — rebuild,
    // ktorý by o nich mlčal, by dal rovnaký súčet pre knihu s investíciami
    // aj bez nich (defekt meria `wi124_rebuild_z_logu_zahrna_prijemcov`).
    // Feed hashuje aj label prázdnej tabuľky → bump `FIN_PROJECTION_VERSION`
    // 16 -> 17 (cache starých súčtov je zlý; D-35: rebuild = recompute, nie
    // prepis dát). Pridané **na koniec** — poradie feedov je súčasťou
    // definície súčtu.
    investments::checksum_feed(&mut feed)?;
    // **WI 532 (D-100 #6414):** bločky výdavkov sú obsah knihy, ktorý píše
    // op-log (`expense_attachment_add`) — rebuild, ktorý by o nich mlčal,
    // by dal rovnaký súčet pre knihu s bločkami aj bez nich (defekt meria
    // `wi124_rebuild_z_logu_zahrna_prijemcov`). Feed hashuje aj label
    // prázdnej tabuľky → bump `FIN_PROJECTION_VERSION` 19 → 20 (cache
    // starých súčtov je zlý; D-35: rebuild = recompute). Pridané **na
    // koniec** — poradie feedov je súčasťou definície súčtu.
    expense_attachments::checksum_feed(&mut feed)?;
    // **WI 389 MR1 (rozhodnutie director-a #6783 bod 2):** per-knihové
    // kurzy z MMEX sú obsah knihy, ktorý píše op-log (`book_rate_upsert`)
    // — rebuild, ktorý by o nich mlčal, by dal rovnaký súčet pre knihu s
    // importovanými kurzami aj bez nich (defekt meria
    // `wi124_rebuild_z_logu_zahrna_prijemcov`). Feed hashuje aj label
    // prázdnej tabuľky → bump `FIN_PROJECTION_VERSION` 20 → 21 (cache
    // starých súčtov je zlý; D-35: rebuild = recompute). Pridané **na
    // koniec** — poradie feedov je súčasťou definície súčtu.
    book_rates::checksum_feed(&mut feed)?;
    Ok(h.finalize().to_hex().to_string())
}

// --- projekcia: čistá funkcia logu (D-35) ---------------------------------

/// Aplikuj operáciu na projekciu. **Čistá a deterministická:** všetky
/// hodnoty prichádzajú z `op` (čas `ts` niesla operácia, nikdy `now()`),
/// idempotencia cez `fin_applied_op` (`INSERT OR IGNORE` — druhá aplikácia
/// tej istej `op_id` je no-op, projekcia bez driftu).
///
/// Volá sa (a) z WS appendu v tej istej transakcii, (b) z REST appendu v
/// tej istej transakcii, (c) z `rebuild_projection` pri rebuilde z logu.
pub fn apply_op(conn: &Connection, op: &FinOp, record_hash: &RecordHash) -> Result<(), StoreError> {
    let seen = conn.execute(
        "INSERT OR IGNORE INTO fin_applied_op (op_id, record_hash) VALUES (?1, ?2)",
        params![op.op_id, to_hex(record_hash.as_slice())],
    )?;
    if seen == 0 {
        return Ok(()); // idempotentný replay: aplikované už skôr
    }
    // **WI 396 (rozhodnutie riaditeľa #4694, varianta B):** kompenzácia
    // importnej dávky nesie `undo_of` — id operácie, ktorú vracia
    // (`import_undo` a WI 348 kompenzácie `budget_delete`/`plan_delete`).
    // Zmluva znie „po vrátení importu je dávka, akoby nikdy neprebehla“,
    // preto aplikácia kompenzácie zmaže aj dedup marker kompenzovanej
    // operácie — inak by re-import toho istého súboru skončil
    // `skipped_already_applied` a používateľ by peniaze nedostal späť.
    //
    // Stojí to TU, nie v `undo_import`: `apply_op` je jediné miesto, ktoré
    // volá (a) živý WS append, (b) REST append aj (c) `rebuild_projection`.
    // Marker sa musí správať identicky vo všetkých troch (D-35); mazať ho
    // v REST driveri, ktorý rebuild nevolá, by bol tichý rozpor medzi
    // živou knihou a jej rebuildom (chyba, ktorú meria
    // `t6_rebuild_z_nulky_dava_ten_isty_sucet` a
    // `f18c_rebuild...` na množine markerov).
    mmex_import::clear_compensated_marker(conn, op)?;
    match op.op_type.as_str() {
        "book_create" => apply_book_create(conn, op)?,
        "book_settings_update" => apply_settings_update(conn, op)?,
        "member_add" => apply_member_add(conn, op)?,
        "member_remove" => apply_member_remove(conn, op)?,
        "owner_transfer" => apply_owner_transfer(conn, op)?,
        t if accounts::is_account_op(t) => accounts::apply(conn, op)?,
        t if tags::is_tag_op(t) => tags::apply(conn, op)?,
        t if payees::is_payee_op(t) => payees::apply(conn, op)?,
        t if payee_rules::is_rule_op(t) => payee_rules::apply(conn, op)?,
        t if categories::is_category_op(t) => categories::apply(conn, op)?,
        t if fields::is_field_op(t) => fields::apply(conn, op)?,
        t if attachments::is_attachment_op(t) => attachments::apply(conn, op)?,
        // F18h rez 2 (WI 59): plán je fakt v logu — aplikácia nedrží nič
        // v projekcii (žiadna nová tabuľka = žiadne V14). `fin_applied_op`
        // nad ním platí (idempotencia), rebuild ho prehráva bez efektu.
        t if plans::is_plan_op(t) => plans::apply(conn, op)?,
        // F18j rez 2 (WI 61): rozpočet je fakt v logu — aplikácia nedrží
        // nič v projekcii (žiadna nová tabuľka = žiadne V15). `fin_applied_op`
        // nad ním platí (idempotencia), rebuild ho prehráva bez efektu.
        t if budgets::is_budget_op(t) => budgets::apply(conn, op)?,
        // **WI 262 (F20.1 rez 1):** faktúry sa materializujú v `fin_invoice`
        // + `fin_invoice_item` (V16). `apply` je čistá deterministická
        // funkcia `op` — žiadne `now()`, žiadny dopočet, ktorý by log
        // nepopísal (D-35); idempotenciu drží `fin_applied_op` vyššie a
        // rebuild faktúry prehráva z logu.
        t if invoices::is_invoice_op(t) => invoices::apply(conn, op)?,
        // **WI 265 (F20.3):** projekty sa materializujú v `fin_project`
        // (V18). `apply` je čistá deterministická funkcia `op` — žiadne
        // `now()` (D-35); idempotenciu drží `fin_applied_op` vyššie a
        // rebuild projekty prehráva z logu.
        t if projects::is_project_op(t) => projects::apply(conn, op)?,
        // **WI 267 (F20.2 rez 2):** vydavky sa materializujú v `fin_expense`
        // + append-only `fin_expense_approval` (V19 na slote 19, D-153).
        // Schválený výdaj vytvára `fin_transaction` **tou istou write-
        // cestou** ako iné pohyby (`accounts::apply_txn_create`), `tx_id`
        // je deterministický digest ID vydavku — rebuild dostane ten istý
        // riadok (D-35). Status je cache odvodená z rozhodnutí.
        t if expenses::is_expense_op(t) => expenses::apply(conn, op)?,
        // **WI 276 (F20.4 rez 2):** nohy prepojenia sa materializujú v
        // `fin_payment_link` (V20 na slote 20, OK M2 #3365). `link_id`
        // derivuje `apply` deterministicky zo zoradeného páru (D-35) —
        // rebuild dostane tú istú identitu; unlink je kôš na všetky živé
        // riadky `link_id` naraz (D-09, žiadny hard DELETE).
        t if payment_pairing::is_payment_link_op(t) => payment_pairing::apply(conn, op)?,
        // **WI 278 (F20.2/F20.6):** nastavenie sa materializuje v
        // `fin_setting` (tabuľka z `expenses::MIGRATION_V19`, žiadna nová
        // migrácia). `apply` je deterministický upsert bez `now()` (D-35);
        // idempotenciu drží `fin_applied_op` vyššie. **Súčet sa nemení** —
        // `fin_setting` nie je v feede (konfigurácia, nie obsah; D-35/D-59),
        // preto sa `FIN_PROJECTION_VERSION` nebumpuje. Tabuľku rebuild
        // **maže** (WI 372, #5799) a replay ju obnovuje práve touto
        // operáciou — preto je tento `apply` jediný produkčný zápis do nej.
        t if book_setting::is_book_setting_op(t) => book_setting::apply(conn, op)?,
        // **WI 300 (G5e, #3809):** kompenzácia importnej dávky — invertuje
        // jeden importný krok (tvrdé zmazanie vytvoreného riadku, návrat
        // vysmrčeného do živého). Aplikácia je čistá funkcia `op`
        // (`target_type`/`target_id` niesie operácia, žiadne `now()`,
        // žiadne čítanie logu) — preto ju `rebuild_projection` prehrá
        // bez rozdiču oproti živo ceste (T6: live súčet == rebuild súčet).
        "import_undo" => mmex_import::apply_undo(conn, op)?,
        // **WI 349 (F18k rez 1):** majetok sa materializuje v `fin_asset`
        // (V22 na slote 22, D-62). `apply` je čistá deterministická funkcia
        // `op` — žiadne `now()`, dátum koša aj dátum uzavretia nesie
        // operácia (D-35), preto rebuild dostane tú istú projekciu.
        // **Na rozdiel od `fin_setting` je `fin_asset` vo feede súčtu**
        // (op-logom písaný obsah) → bump `FIN_PROJECTION_VERSION` 15 → 16 a
        // wipe vo rebuilde.
        t if assets::is_asset_op(t) => assets::apply(conn, op)?,
        // **WI 350 (F18l rez 1 krok 2, #4840):** investície sa materializujú
        // v `fin_stock`/`fin_trade`/`fin_price` (V23, krok 1). `apply` je
        // čistá deterministická funkcia `op` — `created_at`/`created_by` z
        // operácie (nikdy `now()`), `gross_minor` počíta **doména**
        // (`money_from_units_price`, jediné zaokrúhlenie) z textov operácie,
        // close/reopen mení len `version` (dátum uzavretia schéma nevie
        // naplniť). Tabule sú vo feede súčtu (krok 1), rebuild ich prehráva
        // z logu — D-35.
        t if investments::is_investment_op(t) => investments::apply(conn, op)?,
        // **WI 532 (D-100 #6414):** bločky sa materializujú v
        // `fin_expense_attachment` (V27). `apply` je čistá deterministická
        // funkcia `op` — `created_at`/`trashed_on`/`created_by` niesie
        // operácia (D-35), povýšenie media blobu je idempotentný UPDATE,
        // ktorý pri rebuilde nesmie zlyhať ak riadok zmizol. Remove je
        // **trash** (D-36), never hard delete. Tabuľka je vo feede súčtu
        // → bump `FIN_PROJECTION_VERSION` 19 → 20 a wipe vo rebuilde.
        t if expense_attachments::is_expense_attachment_op(t) => {
            expense_attachments::apply(conn, op)?
        }
        // **WI 389 MR1 (rozhodnutie director-a #6783 bod 1):** per-knihové
        // kurzy sa materializujú v `fin_book_rate_history` (V30). `apply`
        // je čistá deterministická funkcia `op` — `fetched_at` nesie čas z
        // operácie (`op.ts`, D-35: nikdy `now()`), `INSERT OR REPLACE`
        // prežíva replay aj cross-file import tej istej hodnoty. Tabuľka
        // je vo feede súčtu → bump `FIN_PROJECTION_VERSION` 20 → 21 a
        // wipe vo rebuilde.
        t if book_rates::is_book_rate_op(t) => book_rates::apply(conn, op)?,
        other => {
            // nedosiahnuteľné: `validate_op` bráni neznámy typ už na vstupe
            return Err(sql_err(format!("fin.op: neznamy typ '{other}'")));
        }
    }
    touch_projection_meta(conn, &op.book_id)?;
    // **WI 90 (cross-book prevod):** operácia zmenila projekciu **druhej**
    // knihy tiež. `rebuild_projection` číta len kanál danej knihy a mazi
    // len jej riadky — keby sme zneplatnili meta len zdrojovej knihy,
    // cache súčtu cieľovej knihy by tvrdila hodnotu, ktorú rebuild mení.
    // Aditívne: ostatné typy sa správajú presne ako predtým.
    if op.op_type == "txn_transfer" {
        if let Some(to_book) = op.data.get("to_book_id").and_then(Value::as_str) {
            touch_projection_meta(conn, to_book)?;
        }
    }
    Ok(())
}

fn apply_book_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let s = op
        .data
        .get("settings")
        .cloned()
        .unwrap_or(Value::Object(Map::new()));
    // **WI 275:** apply je replay-vesta — ak by bola prísna, rebuild logov
    // založených pred WI 275 (neznáma mena bez deklarácie, tichá 2) by
    // spadol alebo zmenil checksum. Živá prísnosť je v `pre_append_check`
    // a v REST validácii, **pred** appendom (pravidlo #1788).
    let settings = Settings::from_data(&s, ParseMode::Replay)
        .map_err(|e| sql_err(format!("fin.op book_create: {e}")))?;
    let template = op
        .data
        .get("template")
        .and_then(Value::as_str)
        .unwrap_or("empty");
    conn.execute(
        "INSERT INTO fin_book (book_id, name, template, currency, currency_scale, \
                fiscal_year_start_day, fiscal_year_start_month, date_format, category_separator, \
                default_txn_status, trash_retention_days, created_at, created_by, version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1)",
        params![
            op.book_id,
            op.data.get("name").and_then(Value::as_str).unwrap_or(""),
            template,
            settings.currency,
            settings.currency_scale as i64,
            settings.fiscal_year_start_day as i64,
            settings.fiscal_year_start_month as i64,
            settings.date_format,
            settings.category_separator,
            settings.default_txn_status,
            settings.trash_retention_days as i64,
            op.ts,
            op.by,
        ],
    )?;
    // zakladatel je owner (identita = account id, hex64)
    conn.execute(
        "INSERT OR IGNORE INTO fin_member (book_id, public_key_hex, role) VALUES (?1, ?2, 'owner')",
        params![op.book_id, op.by],
    )?;
    if let Some(cats) = op.data.get("categories").and_then(Value::as_array) {
        for c in cats {
            let (Some(id), Some(name), Some(kind)) = (
                c.get("id").and_then(Value::as_str),
                c.get("name").and_then(Value::as_str),
                c.get("kind").and_then(Value::as_str),
            ) else {
                return Err(sql_err(
                    "fin.op book_create: kategoria vyzaduje id/name/kind",
                ));
            };
            conn.execute(
                // WI 56: implicitná kategória z `book_create` je koreň —
                // dostane **tú istú** materializovanú cestu ako backfill
                // migrácie V11. Rebuild (log od nuly) musí dať identickú
                // projekciu ako živá kniha po migrácii; keby tu cesta
                // zostala '', rebuild-test by porovnával dve rôzne projekcie
                // a tváril sa, že sedią.
                "INSERT OR IGNORE INTO fin_category \
                 (book_id, category_id, name, kind, parent_id, path, depth) \
                 VALUES (?1, ?2, ?3, ?4, NULL, '/' || ?2 || '/', 1)",
                params![op.book_id, id, name, kind],
            )?;
        }
    }
    Ok(())
}

fn apply_settings_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let s = op
        .data
        .get("settings")
        .cloned()
        .unwrap_or(Value::Object(Map::new()));
    // **WI 275:** replay-vesta z toho istého dôvodu ako `apply_book_create`.
    let settings = Settings::from_data(&s, ParseMode::Replay)
        .map_err(|e| sql_err(format!("fin.op book_settings_update: {e}")))?;
    let changed = conn.execute(
        "UPDATE fin_book SET currency = ?2, currency_scale = ?3, fiscal_year_start_day = ?4, \
                fiscal_year_start_month = ?5, date_format = ?6, category_separator = ?7, \
                default_txn_status = ?8, trash_retention_days = ?9, version = version + 1 \
         WHERE book_id = ?1",
        params![
            op.book_id,
            settings.currency,
            settings.currency_scale as i64,
            settings.fiscal_year_start_day as i64,
            settings.fiscal_year_start_month as i64,
            settings.date_format,
            settings.category_separator,
            settings.default_txn_status,
            settings.trash_retention_days as i64,
        ],
    )?;
    if changed == 0 {
        return Err(sql_err("fin.op book_settings_update: kniha neexistuje"));
    }
    Ok(())
}

fn apply_member_add(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let member = op
        .data
        .get("member_hex")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("fin.op member_add: chýba member_hex"))?;
    // **normalizácia na kanonické kódy matice (v2):** starý log môže niesť
    // legacy `editor`/`viewer`; rebuild musí dať tú istú projekciu ako
    // migrácia v2 živého DB — inak by rebuild vrátil nemigrovaný stav.
    let role = canonical_role(
        op.data
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("reader"),
    );
    // **WI 539 (D-100 OK #6508):** `valid_until` (epoch ms) je voliteľné.
    // Staré opy bez poľa (alebo s `null`) → `NULL` = natrvalo (legacy,
    // spätná kompatibilita). Neinteger → **hlasná** chyba (D-64): replay
    // nesmie deformovaný obsah ticho zahodiť.
    let valid_until = match op.data.get("valid_until") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| sql_err("fin.op member_add: valid_until musi byt integer (epoch ms)"))?,
        ),
    };
    // **WI 539 (predĺženie):** upsert namiesto holého INSERT — `member_add`
    // na existujúceho člena predlžuje prístup (a voliteľne mení rolu).
    // Rolu mení **len** vtedy, keď op niesie explicitný kľúč `role`:
    // brána normalizuje chýbajúcu rolu na `reader`, predĺženie bez
    // explicitnej rolu by tak ticho znížilo existujúcu rolu člena (napr.
    // účtovníka na čitateľa). Nový člen (žiaden konflikt) sa správa ako
    // predtým. Deterministické: replay toho istého op-u dáva tú istú
    // projekciu (`fin_applied_op` idempotencia + CASE nad explicitnosťou
    // z op-u).
    let role_explicit = i64::from(op.data.get("role").is_some());
    conn.execute(
        "INSERT INTO fin_member (book_id, public_key_hex, role, valid_until) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (book_id, public_key_hex) DO UPDATE SET \
             valid_until = excluded.valid_until, \
             role = CASE WHEN ?5 = 1 THEN excluded.role ELSE fin_member.role END",
        params![op.book_id, member, role, valid_until, role_explicit],
    )?;
    Ok(())
}

fn apply_member_remove(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let member = op
        .data
        .get("member_hex")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("fin.op member_remove: chýba member_hex"))?;
    conn.execute(
        "DELETE FROM fin_member WHERE book_id = ?1 AND public_key_hex = ?2",
        params![op.book_id, member],
    )?;
    // **WI 351 (podmienka 4):** uložené filtre patria **členovi** —
    // odchodom z knihy strácajú zmysel aj oprávnenie (filter viaže na
    // `owner_hex`). Mažú sa v **tej istej transakcii** ako `fin_member`
    // (toto je `apply_op` vnútri `store.transactional`), aby projekcia
    // nikdy neobsahovala filter člena, ktorý v knihe nie je — ani
    // naopak. Deterministické: derivované z `op`, nie z času (D-35).
    // Pri purgu knihy o riadky dbá `PURGE_SQL` (WI 295).
    conn.execute(
        "DELETE FROM fin_saved_filter WHERE book_id = ?1 AND owner_hex = ?2",
        params![op.book_id, member],
    )?;
    Ok(())
}

/// **Prevod vlastníctva (doc 1018 §4):** cieľ sa stáva `owner`, doterajší
/// owner **nezaniká** — zostáva v knihe ako `manager` (rozhodnutie:
/// konzervatívny stav, bývalý vlastník neprichádza o prístup ani nespadne
/// na Čitateľa; Správca je najvyššia rola bez vlastníctva). Deterministické:
/// obe hodnoty derivujeme z `op` + aktuálneho stavu projekcie, nie z času.
fn apply_owner_transfer(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let target = op
        .data
        .get("member_hex")
        .and_then(Value::as_str)
        .ok_or_else(|| sql_err("fin.op owner_transfer: chýba member_hex"))?;
    let demoted = conn.execute(
        "UPDATE fin_member SET role = 'manager' WHERE book_id = ?1 AND role = 'owner'",
        params![op.book_id],
    )?;
    // **WI 539:** povyšovaný owner dostáva `valid_until = NULL` — časovo
    // obmedzený prístup je pre roly pod vlastníctvom (Účtovník a nižšie);
    // owner s expiráciou by bol nezvládnuteľný stav (member_add ownera
    // nepriradzuje, extend ownera brána odmietne — jediné riešenie by bol
    // ďalší owner_transfer). Deterministické: hodnota je konštanta, nie
    // hodiny (D-35).
    let promoted = conn.execute(
        "UPDATE fin_member SET role = 'owner', valid_until = NULL \
         WHERE book_id = ?1 AND public_key_hex = ?2",
        params![op.book_id, target],
    )?;
    if demoted == 0 || promoted == 0 {
        // nedosiahnuteľné cez bránu (owner aj cieľ sú overení pred alloc_seq);
        // projekcia nesmie ticho pustiť polovičný prevod
        return Err(sql_err(
            "fin.op owner_transfer: owner ani ciel nie su v projekcii",
        ));
    }
    Ok(())
}

/// **D-59 (variant A):** zápis nesmie počítať súčet.
///
/// Nastaví `projection_version` na aktuálnu verziu logiky a **zneplatní** cache:
/// `checksum = ''` a `checksum_version = 0`. Žiadny read tabuliek projekcie,
/// žiadny hash — teda zápis je O(1) bez ohľadu na to, koľko riadkov kniha má.
/// (Dovtorajšia verzia volala `book_checksum`, čo bolo ~1,7 µs na existujúci
/// riadok na operáciu; pri 2 000 riadkoch a 250 operáciách to bol väčšina času.)
fn touch_projection_meta(conn: &Connection, book_id: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO fin_projection_meta (book_id, projection_version, checksum, checksum_version) \
         VALUES (?1, ?2, '', 0) \
         ON CONFLICT(book_id) DO UPDATE SET projection_version = excluded.projection_version, \
                                            checksum = '', \
                                            checksum_version = 0",
        params![book_id, FIN_PROJECTION_VERSION],
    )?;
    Ok(())
}

pub(crate) fn sql_err(msg: impl Into<String>) -> StoreError {
    StoreError::ModuleFailure(msg.into())
}

// --- rebuild projekcie z logu (D-35) ---------------------------------------

/// **Rebuild:** vymaž projekciu knihy a znova aplikuj všetky `fin.op` z
/// jej logu od nuly. Deterministické: rovnaký log → rovnaká projekcia →
/// rovnaký checksum (test `f18a_rebuild_projection_matches_live_checksum`).
/// `fin_projection_meta` sa prepíše aktuálnou `FIN_PROJECTION_VERSION` —
/// tak funguje „zmena logiky = bump verzie + rebuild“ (D-35).
pub fn rebuild_projection(store: &mut Store, book_id: &str) -> Result<String, StoreError> {
    if !is_uuid(book_id) {
        return Err(sql_err("rebuild: book_id musi byt UUID"));
    }
    let channel = {
        let conn = store.read_conn();
        book_channel_id(conn, book_id)?.ok_or(StoreError::NoSuchChannel([0u8; 32]))?
    };
    let log = store.channel_log(&channel)?;
    store.transactional(|tx| {
        tx.execute("DELETE FROM fin_book WHERE book_id = ?1", params![book_id])?;
        tx.execute(
            "DELETE FROM fin_member WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_category WHERE book_id = ?1",
            params![book_id],
        )?;
        // F18c: bez týchto dvoch by rebuild zanechal staré účty a transakcie
        // vedľa novopoužitých a súčet by sedel len náhodou
        tx.execute(
            "DELETE FROM fin_account WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_transaction WHERE book_id = ?1",
            params![book_id],
        )?;
        // WI 263 (F19e-3): väzby nôh sa mažu spolu s transakciami — bez
        // toho by replay `txn_create` s `transfer_link` narazil na PK
        // `(book_id, tx_id)` a rebuild zlyhal (tá istá logika ako pri
        // `fin_tx_split` a `fin_payee`).
        tx.execute(
            "DELETE FROM fin_transfer_link WHERE book_id = ?1",
            params![book_id],
        )?;
        // F18e: prípojka sa maže pred štítkami, aby medzi nimi nikdy
        // nevznikol sirotek (aj bez FK je to poriadok, ktorý sa nedá pokaziť)
        tx.execute(
            "DELETE FROM fin_tx_tag WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_tag WHERE book_id = ?1",
            params![book_id],
        )?;
        // F18e rez 1 (WI 124): príjemcovia sa mažu samostatne. Bez tohto by
        // replay `payee_create` narazil na PRIMÁRNY KĽÚČ (riadok tam už leží)
        // a rebuild by zlyhal — nie preto, že by log bol zlý, ale preto, že
        // projekcia nebola vymazaná. (`payee_trash` je UPDATE, ten by sa
        // naopak aplikoval na starý riadok a dal by zlý stav.)
        tx.execute(
            "DELETE FROM fin_payee WHERE book_id = ?1",
            params![book_id],
        )?;
        // F18g rez 1 (WI 58): aj prilohy sa musia mazať — inak replay
        // `attachment_add` narazí na PRIMARY KEY (UNIQUE constraint,
        // 1555) a rebuild zlyhá. Test:
        // `f18g_rebuild_z_logu_s_prilohami_sedi_s_zivou_projekciou`.
        tx.execute(
            "DELETE FROM fin_attachment WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 532 (D-100 #6414):** bločky výdavkov — `expense_attachments::
        // apply_add` píše plain INSERTom; bez vymazania by replay
        // `expense_attachment_add` narazil na PRIMARY KEY `(book_id,
        // attachment_id)` a rebuild zlyhal (tá istá logika ako pri
        // `fin_attachment`, WI 58). Mažu sa **celé**, aj riadky s
        // `trashed_on` — kôš je súčasť obsahu, nie dôvod nechať ho prežiť
        // prepočet (rovnako ako `fin_asset`). Meria
        // `wi532_rebuild_po_wipe_znovu_naplni_blocky_z_logu`.
        tx.execute(
            "DELETE FROM fin_expense_attachment WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 389 MR1 (rozhodnutie director-a #6783):** per-knihové kurzy
        // — `book_rates::apply` píše `INSERT OR REPLACE` kľúčom PK
        // `(book_id, pair, date, source)`. Bez vymazania by rebuild zanechal
        // staré kurzy a replay by nad nimi stál REPLACE — projekcia by po
        // rebuildu tvrdila zmes starého a nového stavu namiesto čistého
        // prepočtu logu (T6). Mažu sa **celé** per kniha; replay
        // `book_rate_upsert` ich obnoví z logu (na rozdiel od
        // `fin_reminder_log` — tá je mimo logu operácií). Rovnaká logika ako
        // `fin_expense_attachment` (WI 532) a `fin_asset` (WI 349).
        tx.execute(
            "DELETE FROM fin_book_rate_history WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 267 (F20.2 rez 2):** vydavky aj ich rozhodnutia — obe tabuľky
        // píše `apply_op` plain INSERTom; bez vymazania by replay narazil na
        // PK a rebuild zlyhal (tá istá logika ako pri `fin_payee`,
        // `fin_attachment`). Rozhodnutia **pred** vydavkom — osirotené
        // rozhodnutie bez vydavku by v medzistave nemalo k čomu sa viazať.
        tx.execute(
            "DELETE FROM fin_expense_approval WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_expense WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 372 (rozhodnutie riaditeľa #5799):** `fin_setting` sa od tohto
        // rezu **maže**. Premisa, ktorá tu stála predtým — „nie je
        // odvoditeľná z logu obsahu, preto sa nemaže“ — padla WI 278, ktoré
        // do tabuľky pridalo write-cestu `book_setting_set`. Cenzus na báze
        // `d8ef19d`: jediné produkčné `INSERT INTO fin_setting` je
        // `book_setting.rs:345` a je to apply operácie `book_setting_set`;
        // migrácia V19 (`expenses.rs:303`) tabuľku len `CREATE`-uje, žiadny
        // seed ani default sa do nej nepíše (výchozie hodnoty sa počítajú až
        // pri čítaní — `expenses.rs:331`, `reminders.rs:135`,
        // `finance_backup.rs:341`) a žiadne dynamické SQL meno tabuľe
        // neskladá. Každá produkčná hodnota je obnoviteľná z logu, preto je
        // per-knihné vymazanie vo wipe bezpečné; `PURGE_SQL` (`:1232`) ju
        // mažie a `COUNT_SQL` (`:1301`) ju počíta už dávno.
        // **Poradie:** celý wipe beží v tej istej SQLite transakcii PRED
        // replayom, a práve preto tu nastavenie musí byť vymazané —
        // operácie, ktoré ho čítajú (`expense_approve` číta politiku,
        // `invoice_create` číta daňové údaje knihy), sa replayujú až po wipe
        // a musia dostať hodnotu, ktorá platila **v čase tej ktorej
        // operácie**, nie konečnú hodnotu na konci logu.
        // **Čo prežitie tabuľe spôsobovalo (karta 303):** replay hodnotil
        // každú politiku-závislú operáciu proti **konečnej** hodnote.
        // `apply_approve` si politiku číta sám (`policy_raw`) a pred WI 303
        // vytvoril peniažny pohyb len ak `new_status == "approved"` — preto
        // po zvýšení `required_approvers` **po** dovŕšení kvóra rebuild pohyb
        // nevytvoril. Merané na `8456268` (pred WI 303, merge `c75a974`):
        // pred rebuildom `tx_id` nastavený a `fin_transaction` 1 riadok, po
        // rebuildu `tx_id = null` a 0 riadkov. Od WI 303 je pohyb operácia v
        // logu; toto je zvyšná politická polovica tej istej príčiny.
        // Meria `wi372_snimka_bez_nastavenia_ostane_prazdna_po_rebuilde`:
        // faktúra vystavená bez `book.ico` nesmie po rebuilde dostať IČO,
        // ktoré pri vystavení neexistovalo.
        // **Dôsledok pre testy:** test, ktorý píše do `fin_setting` priamo
        // SQL-om mimo logu, si simuluje stav, ktorý produkcia nevie
        // vytvoriť — taká hodnota po rebuildu zmizne a je to správne
        // správanie. Testy, ktoré rebuild volajú, preto píšu nastavenie cez
        // operáciu `book_setting_set` (`finance_wi267_expenses_write.rs`,
        // `finance_wi304_pointer_rowcount.rs`).
        tx.execute(
            "DELETE FROM fin_setting WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 276 (nález pri teste `wi276_purge_a_rebuild_wipe_nesme_
        // ostatne_tabulky`):** faktúry a ich položky sa v rebuildovom wipe
        // dosiaľ **nemazali** — `invoices::apply_create` píše plain INSERTom
        // (WI 262) a replay `invoice_create` narazil na UNIQUE
        // `(book_id, kind, number)`: rebuild knihy s hocijakou faktúrou
        // zlyhal (SQLite 2067). WI 262 rebuild s faktúrou nikdy netestoval,
        // defekt bol latentný na maine. Položky **pred** faktúrou — tá istá
        // logika poriadku ako pri `fin_tx_split`/`fin_transaction`.
        tx.execute(
            "DELETE FROM fin_invoice_item WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_invoice WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 276 (F20.4 rez 2):** nohy prepojenia — `apply` píše plain
        // INSERTom; bez vymazania by replay `payment_link_create` narazil
        // na PK `(book_id, tx_id, invoice_id)` a rebuild zlyhal (tá istá
        // logika ako pri `fin_payee`, `fin_attachment`, `fin_transfer_link`).
        tx.execute(
            "DELETE FROM fin_payment_link WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 349 (F18k rez 1):** majetok — `assets::apply_create` píše
        // plain INSERTom; bez vymazania by replay `asset_create` narazil na
        // PK `(book_id, asset_id)` a rebuild zlyhal (tá istá logika ako pri
        // `fin_payee`, `fin_attachment`, `fin_payment_link`). Maže sa celá,
        // aj riadky s `trashed_at` — kôš je súčasť obsahu, nie dôvod nechať
        // ho prežiť prepočet.
        tx.execute(
            "DELETE FROM fin_asset WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 350 (F18l rez 1, krok 1):** investície — ceny a obchody sa
        // mažú **pred** akciou (poradie ako pri `fin_invoice_item` /
        // `fin_invoice`); bez vymazania by replay `stock_create`/`trade_*`/
        // `price_set` (druhý rez karty) narazil na PK `(book_id, stock_id)` /
        // `(book_id, trade_id)` / `(book_id, stock_id, date)` a rebuild
        // zlyhal — tá istá logika ako pri `fin_payee`, `fin_attachment`,
        // `fin_payment_link`, `fin_asset`. Krok 1 ešte nepozná operácie,
        // ktoré by tieto tabule replayom obnovili: wipe je pripravený pred
        // nimi a mení sa per kniha, nie celá tabuľa (meria
        // `wi350_wipe_rebuildu_vymaze_nove_tabule_a_nesmie_riadky_inych_knih`).
        tx.execute(
            "DELETE FROM fin_price WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_trade WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_stock WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 338 (F20.7 G2a):** `fin_reminder_log` sa maže **celá per
        // kniha** (brána WI 295: tabuľa je dáta knihy, nie exemptovaná).
        // Replay ju **neobnoví** — na rozdiel od všetkých ostatných tabúľ
        // tu nie je žiadna operácia, ktorú by rebuild aplikoval znova
        // (tabuľa je zámerne mimo logu operácií, D-178). Dôsledok je
        // zdokumentovaný a zmeraný (`wi338_rebuild_knihy_vymaze_log`): po
        // rebuildu kniha nevie, kedy naposledy upomínala, a ďalší beh
        // vygeneruje upomienku znova. To je menšia chyba než nechať riadky
        // viazané na `book_id`, ktorý rebuild práve prešiel (osirotený
        // stav, ktorý nič nevie obnoviť), a G2b (odosielanie) dostane tú
        // istú istotu, akú má rebuild všade inde: projekcia po rebuildu
        // obsahuje len to, čo vie log postaviť.
        tx.execute(
            "DELETE FROM fin_reminder_log WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 536 (D-100 OK #6507):** `fin_expense_reminder_log` sa maže
        // **celá per kniha** — presne ten istý argument ako `fin_reminder_log`
        // (ponaučenie G4: zabudnúť tabuľku do wipe listu → rebuild o nej príde;
        // brána WI 295: tabuľa je dáta knihy, nie exemptovaná). Replay ju
        // **neobnoví** — tabuľa je mimo logu operácií (D-178), takže po
        // rebuildu kniha nevie, kedy naposledy upomínala čakajúce výdavky, a
        // ďalší beh `POST …/expense-reminders/run` ju vygeneruje znova.
        // Merané `wi536_rebuild_po_wipe_vymaze_a_run_obnovi`.
        tx.execute(
            "DELETE FROM fin_expense_reminder_log WHERE book_id = ?1",
            params![book_id],
        )?;
        // **WI 290 (kind:bug):** projekty a vlastné polia —
        // `projects::apply_create` (`projects.rs:455`) aj
        // `fields::apply_create` / `apply_value_set` (`fields.rs:810`, :895)
        // píšu **plain INSERTom**. Bez vymazania by replay `project_create`
        // narazil na PK `(book_id, project_id)` a UNIQUE
        // `fin_project_name (book_id, kind, lower(name))`, replay
        // `field_create`/`field_value_set` na ich PK — rebuild knihy s
        // hocijakým projektom alebo vlastným poľom zlyhal (SQLite 2067).
        // Tá istá latentná chyba, ktorú WI 267 opravil pre výdavky a WI 276
        // pre faktúry; test `wi290_rebuild_knihy_s_projektom_a_polom_zlyhal_na_pk`.
        // `fin_tx_split` tu nie je — ten si `apply` maže sám per transakcia
        // (`splits.rs:311`), takže replay je idempotentný aj bez wipe
        // (svedomie drží test `wi290_split_sa_replayne_lebo_apply_maže_per_transakciu`).
        // **Hodnoty pred definíciami** — tá istá poriadková logika ako v
        // `PURGE_SQL` (osirotená hodnota bez definície nesmie v medzistave
        // existovať), projekty samostatne (viazaný `project_id` na
        // transakciách mizne spolu s `fin_transaction` vyššie).
        tx.execute(
            "DELETE FROM fin_field_value WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_field_def WHERE book_id = ?1",
            params![book_id],
        )?;
        tx.execute(
            "DELETE FROM fin_project WHERE book_id = ?1",
            params![book_id],
        )?;
        // marker `fin_applied_op` patrí operáciám tohto logu — bez ich
        // vymazania by rebuild nedostal ani jednu aplikáciu (idempotencia)
        //
        // **WI 170, DoD bod 4 (review M3 na !81): log sa parsuje PRÁVE RAZ.**
        // Predtým boli dve slučky nad tým istým `log`, každá s vlastnou
        // politikou zlyhania — marker loop toleroval (`if let Ok`), apply loop
        // zlyhával tvrdo (`?`). Dve slučky, ten istý log, dva postoje k tej
        // istej chybe. Rozdiel nezpôsoboval stratu dát (neprečítateľná veta
        // by zlyhala aj v druhej slučke a transakcia by sa zrolovala), ale
        // bol to pozemok pre budúci omyl: kto by v prvej slučke pridal filter
        // alebo vrátil režim na `Live`, dostane tichý rozpor, ktorý druhá
        // slučka odhalí až ako smrť rebuildu na vlastnom logu.
        //
        // Namiesto hlasnosti na dvoch miestach je preto **jedno miesto parse**
        // a dve použitia výsledku. Politika zlyhania sa nemôže rozísť, lebo
        // neexistujú dve. Poradie dvoch passov sa zachováva: najprv sa zmažú
        // všetky markery, až potom sa aplikuje — keby sa to preklíčovalo,
        // aplikácia by si zmazala vlastný marker a idempotencia by bola preč.
        //
        // **WI 162 (rozhodnutie riaditeľa #1788): parse beží v
        // `ParseMode::Replay`.** Tento log sme už raz prijali; nová stráž tu
        // nesmie rozhodovať o minulosti — pozri [`ParseMode`].
        let mut ops: Vec<(FinOp, RecordHash)> = Vec::with_capacity(log.len());
        for (_, _, raw) in &log {
            let env = Envelope::decode(raw).map_err(StoreError::NotEnvelope)?;
            if env.kind != RecordKind::FinOp {
                continue; // iné druhy do ledger kanála nepatria; rebuild ich ignoruje
            }
            let payload = env.payload().map_err(StoreError::NotEnvelope)?;
            let op = match payload {
                Payload::FinOp { op } => op,
                _ => continue,
            };
            let parsed = parse_op_in(&op, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
            ops.push((parsed, env.hash()));
        }
        for (parsed, _) in &ops {
            tx.execute(
                "DELETE FROM fin_applied_op WHERE op_id = ?1",
                params![parsed.op_id],
            )?;
        }
        for (parsed, hash) in &ops {
            apply_op(tx, parsed, hash)?;
        }
        Ok(())
    })?;
    let conn = store.read_conn();
    book_checksum(conn, book_id)
}

// --- stráž kľúča `undo_of`: jedno pravidlo, dva kanály (WI 422) -------------

/// **WI 422 (poznámka riaditeľa #4889):** jediné miesto, ktoré zakazuje
/// používateľským kanálom poslať `undo_of` nad `budget_delete`/`plan_delete`.
///
/// `undo_of` menuje operáciu, ktorej sa má zmazať dedup marker `fin_applied_op`.
/// Píše ho výhradne davková kompenzácia (`mmex_import::undo_import`) — tá má
/// **vlastný** append (`append → parse_op → gate_op → apply_op`) a týmito
/// dvermi neprechádza. Ktorýkoľvek iný kanál by zmazal marker cudzej operácie a
/// odomkol jej druhú aplikáciu, napríklad re-import peňazí.
///
/// Pravidlo je **jedno** a volajú ho oba používateľské kanály — WS
/// [`pre_append_check`] aj REST `rest_accounts::submit_core` — lebo dvaja
/// rozchádzaní strážcovia sa rozídujú a chytil by to až test druhej rodiny
/// (**D-37**, precedent `gate_op`). Líšia sa len kanálom v kóde, aby klient
/// rozlíšil, kadiaľ mu chyba prišla (**D-127**).
pub(crate) fn reject_user_undo_of(op: &FinOp, channel: &str) -> Result<(), ModuleOpError> {
    if matches!(op.op_type.as_str(), "budget_delete" | "plan_delete")
        && op.data.get("undo_of").is_some()
    {
        return Err(ModuleOpError::new(format!(
            "import_undo_{channel}_unsupported: undo_of je kľúč kompenzácie davky — \
             budget_delete/plan_delete s ním posiela iba REST \
             POST /m/finance/books/<book>/import/undo"
        )));
    }
    Ok(())
}

// --- WS stavová brána (pred alloc_seq, D-37) -------------------------------

/// Stavová kontrola `fin.op` **pred** alokáciou poradia. Vracia parsnutú
/// operáciu, ktorú `ws.rs` projektuje v transakcii appendu. Dôvody Rejectu
/// (strojovo rozlíšiteľné v texte): `not_ledger_channel`, `author_mismatch`,
/// `book_channel_mismatch` (WI 112 — operácia musí putovať do kanála
/// `fin:<book_id>` tej istej knihy), `not_member`, `not_owner`, `not_manager`, `expected_version`,
/// `currency_scale`, `book_exists`, `book_not_found`, `already_member`,
/// `not_member_target`, `owner_immutable`, `cannot_touch_owner`,
/// `owner_self_transfer`, `invalid_role`, `account_not_found`.
/// (`not_manager`/`cannot_touch_owner`/`owner_self_transfer` sú nové dôvody
/// matice 5 rolí z doc 1018 §4 — dokumentované v tabuľke `role_allows`.)
/// F18d rez 1 pridáva dôvody splitu: `split_too_few`, `split_row_zero`,
/// `split_sum_mismatch`, `split_overflow`, `category_and_split`,
/// `split_id_duplicate` (a `statement_locked` už strážil zámok F18c).
pub fn pre_append_check(
    store: &Store,
    channel: &Channel,
    env: &Envelope,
    author_account: &[u8; 32],
    limits: &myhsn_core::modules::ModuleLimits,
) -> Result<FinOp, ModuleOpError> {
    let raw = match env.payload() {
        Ok(Payload::FinOp { op }) => op,
        _ => return Err(ModuleOpError::new("fin.op: payload nie je FinOp")),
    };
    let op = parse_op(&raw)?;

    // (1) len ledger kanál — inak by sa dal obsah knihy písať do wall kanála
    if channel.kind != ChannelKind::Ledger {
        return Err(ModuleOpError::new(
            "not_ledger_channel: fin.op patrí len do ledger kanála (kniha)",
        ));
    }
    // (2) podpisovatel = ucet v `by` (inak by jeden clen pisal za druheho)
    if op.by != to_hex(author_account) {
        return Err(ModuleOpError::new(
            "author_mismatch: fin.op musi podpisat ucet uvedeny v 'by'",
        ));
    }
    // (2b) WI 112: ledger kanál je len jeden per kniha (`fin:<book_id>`,
    // D-35) a operácia musí putovať do kanála **tej istej** knihy, o ktorej
    // hovorí. Dosiaľ (1) viazala len druh kanála a rola sa overovala voči
    // `op.book_id` — člen A s rolou v B appendol operáciu s `book_id = B`
    // do logu knihy A: projekcia B sa zmenila, ale rebuild B (číta len
    // kanál `fin:B`) by operáciu stratil; záznam by visel v cudzom logu.
    // REST viazané správne je (kanál derivuje z `book_id`,
    // `rest_accounts.rs::submit`); tu viažeme WS cestu. Je to pred replay
    // skratkou zámerne: replay je retry **toho istého** kanála, viazanie
    // prepustí; cross-channel replay by bol znečistenie cudzieho logu.
    if channel.name != format!("{LEDGER_PREFIX}{}", op.book_id) {
        return Err(ModuleOpError::new(
            "book_channel_mismatch: fin.op patrí len do kanála 'fin:<book_id>' tej istej knihy",
        ));
    }
    let conn = store.read_conn();

    // (3) idempotentny replay: op_id uz bol aplikovany → nechaj prejst bez
    //     dalsich kontrol (aplikacia bude no-op; druhemu odoslaniu nesmieme
    //     davat expected_version/not_member — to by zamienilo replay za
    //     conflict). Over D-35: replay mení len razitko, nie obsah.
    let applied: bool = conn
        .query_row(
            "SELECT 1 FROM fin_applied_op WHERE op_id = ?1",
            params![op.op_id],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if applied {
        return Ok(op);
    }

    // (3b) **WI 539 (D-64, podmienka 1 rozhodnutia #6508):** expirovaný
    // prístup končí **hlasným** kódom aj mimo REST — member s prepadnutým
    // `fin_member.valid_until` nesmie appendnuť do knihy nič (ani členstvo,
    // ani rodinné opy), a odmietnutie je `access_expired`, nie tichý
    // `not_member`/`not_manager` ani `neznamy typ`. Gate číta hodiny tu
    // (doména nevidí hodiny — referenčný čas je parameter kam volania);
    // sémantika hranice je `now >= valid_until` = expirované (exkluzívny
    // koniec, [`is_access_expired`]). Kontrola beží **pred** typovými
    // pravidlami, takže pokryje celý match nižšie vrátane pasce
    // `neznamy typ` (WI 349/350/532) — replay už aplikovanej op-y sem
    // nedosiahne (kontrola `applied` beží skôr; replay mení len razítko).
    // `book_create` netrpí: autor novej knihy ešte členom nie je (None →
    // prejde, prípadné `not_member`/`book_exists` riešia typové pravidlá).
    if let Some(vu) = member_valid_until(conn, &op.book_id, &to_hex(author_account))
        .map_err(|e| ModuleOpError::new(e.to_string()))?
    {
        if is_access_expired(vu, now_millis()) {
            return Err(ModuleOpError::new(format!(
                "access_expired: clensky pristup k knihe vyprsal (valid_until {vu} epoch ms)"
            )));
        }
    }

    let book = book_row(conn, &op.book_id).map_err(|e| ModuleOpError::new(e.to_string()))?;

    // (4) typove pravidlá
    match op.op_type.as_str() {
        "book_create" => {
            if book.is_some() {
                return Err(ModuleOpError::new("book_exists: kniha uz existuje"));
            }
            let settings_v = op
                .data
                .get("settings")
                .cloned()
                .unwrap_or(Value::Object(Map::new()));
            // **WI 275 (D-75):** živá brána — Live resolver, neznáma mena bez
            // deklarovanej škály = `currency_scale_unknown`, nie tichá 2.
            let settings =
                Settings::from_data(&settings_v, ParseMode::Live).map_err(ModuleOpError::new)?;
            let template = op
                .data
                .get("template")
                .and_then(Value::as_str)
                .unwrap_or("empty");
            if !TEMPLATES.contains(&template) {
                return Err(ModuleOpError::new(format!(
                    "invalid_template: template je len {}",
                    TEMPLATES.join(" | ")
                )));
            }
            check_amount_data(&op, settings.currency_scale)?;
        }
        "book_settings_update" => {
            let b = book.ok_or_else(|| ModuleOpError::new("book_not_found: kniha neexistuje"))?;
            // §4: nastavenia menia Vlastník aj Správca (zmena meny/rokovania
            // je správa knihy, nie transakcia); Účtovník/Člen/Čitateľ nie.
            require_role(
                conn,
                &op.book_id,
                author_account,
                "settings_update",
                "not_manager",
            )?;
            let current = b["version"].as_i64().unwrap_or(0);
            match op.expected_version {
                Some(v) if v == current => {}
                Some(v) => {
                    return Err(ModuleOpError::new(format!(
                        "expected_version: kniha je na verzii {current}, operacia cakala {v}"
                    )))
                }
                None => {
                    return Err(ModuleOpError::new(
                        "expected_version: book_settings_update vyzaduje expected_version",
                    ))
                }
            }
            let settings_v = op
                .data
                .get("settings")
                .cloned()
                .unwrap_or(Value::Object(Map::new()));
            // **WI 275 (D-75):** živá brána — Live resolver, neznáma mena bez
            // deklarovanej škály = `currency_scale_unknown`, nie tichá 2.
            let settings =
                Settings::from_data(&settings_v, ParseMode::Live).map_err(ModuleOpError::new)?;
            check_amount_data(&op, settings.currency_scale)?;
        }
        "member_add" | "member_remove" => {
            if book.is_none() {
                return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
            }
            // §4: členov spravuje Vlastník aj Správca (stĺpec "členovia"),
            // Správca však nesiahne na ownera — "áno (nie vlastníka)".
            require_role(
                conn,
                &op.book_id,
                author_account,
                op.op_type.as_str(),
                "not_manager",
            )?;
            let member = op
                .data
                .get("member_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleOpError::new("member_hex je povinny (hex64)"))?;
            if !is_hex64(member) {
                return Err(ModuleOpError::new("member_hex musi byt hex 64 znakov"));
            }
            let role = op
                .data
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("reader");
            if op.op_type == "member_add" {
                if !is_assignable_role(role) {
                    return Err(ModuleOpError::new(
                        "invalid_role: member_add smie dat len manager | accountant | member | reader \
                         (alias editor | viewer); owner sa prevadza cez owner_transfer",
                    ));
                }
                // **WI 539 (D-100 OK #6508):** voliteľné `valid_until`
                // (epoch ms) — časovo obmedzený prístup (Účtovník a
                // nižšie). Validácia je **hlasná** (D-64): neinteger alebo
                // záporná hodnota → `member_valid_until_invalid`, nie tiché
                // NULL a nie SQL chyba až pri apply.
                let valid_until = match op.data.get("valid_until") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let vu = v.as_i64().ok_or_else(|| {
                            ModuleOpError::new(
                                "member_valid_until_invalid: valid_until musi byt integer (epoch ms)",
                            )
                        })?;
                        if vu < 0 {
                            return Err(ModuleOpError::new(
                                "member_valid_until_invalid: valid_until musi byt nezaporny (epoch ms)",
                            ));
                        }
                        Some(vu)
                    }
                };
                let existing_role = member_role(conn, &op.book_id, member)
                    .map_err(|e| ModuleOpError::new(e.to_string()))?;
                if let Some(existing_role) = existing_role {
                    if valid_until.is_none() {
                        // bez `valid_until` sa správanie nemení — duplicate
                        // ostáva `already_member` (spätná kompatibilita).
                        return Err(ModuleOpError::new(
                            "already_member: ucet uz je clenom knihy",
                        ));
                    }
                    // **Predĺženie (WI 539):** member_add s `valid_until` na
                    // existujúceho člena = upsert (rolu mení len explicitný
                    // kľúč `role`, pozri [`apply_member_add`]). Owner sa
                    // nedotýka nikto — rovnaká ochrana ako `member_remove`.
                    if canonical_role(&existing_role) == "owner" {
                        if member == to_hex(author_account) {
                            return Err(ModuleOpError::new(
                                "owner_immutable: owner sa neda odomocnit ani menit — pouzi owner_transfer",
                            ));
                        }
                        return Err(ModuleOpError::new(
                            "cannot_touch_owner: spravca nesmie menit ani predlzyovat ownera",
                        ));
                    }
                }
            } else {
                let target_role = member_role(conn, &op.book_id, member)
                    .map_err(|e| ModuleOpError::new(e.to_string()))?;
                let Some(target_role) = target_role else {
                    return Err(ModuleOpError::new(
                        "not_member_target: ucet nie je clenom knihy",
                    ));
                };
                if canonical_role(&target_role) == "owner" {
                    if member == to_hex(author_account) {
                        return Err(ModuleOpError::new(
                            "owner_immutable: owner sa neda odomocnit — pouzi owner_transfer",
                        ));
                    }
                    return Err(ModuleOpError::new(
                        "cannot_touch_owner: spravca nesmie odomocnit ani menit ownera",
                    ));
                }
                // vlastné odchádzanie managera z knihy je povolené (owner
                // v knihe ostáva); member/reader sem nedosiahnu — brána hore
            }
            check_amount_data(&op, book_currency_scale(conn, &op.book_id)?)?;
        }
        "owner_transfer" => {
            if book.is_none() {
                return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
            }
            // §4: prevod vlastníctva nie je v stĺpcoch Správcu — len Vlastník
            require_role(
                conn,
                &op.book_id,
                author_account,
                "owner_transfer",
                "not_owner",
            )?;
            let target = op
                .data
                .get("member_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleOpError::new("member_hex je povinny (hex64)"))?;
            if !is_hex64(target) {
                return Err(ModuleOpError::new("member_hex musi byt hex 64 znakov"));
            }
            if member_role(conn, &op.book_id, target)
                .map_err(|e| ModuleOpError::new(e.to_string()))?
                .is_none()
            {
                return Err(ModuleOpError::new(
                    "not_member_target: ciel nie je clenom knihy",
                ));
            }
            if target == to_hex(author_account) {
                return Err(ModuleOpError::new(
                    "owner_self_transfer: owner uz je ownerom (prevod na seba je no-op)",
                ));
            }
            check_amount_data(&op, book_currency_scale(conn, &op.book_id)?)?;
        }
        // **WI 300 (G5e, #3809):** `import_undo` cez WS odmietame menovitým
        // kódom — precedent `transfer_ws_unsupported` vyššie. Dôvod nie je
        // technický nedostatok kanála, ale **dávková sémantika**: undo
        // vyhodnocuje guard dependencií a píše kompenzácie pre celú dávku v
        // **jednej** transakcii (`mmex_import::undo_import`). WS frame pripája
        // jednu operáciu a nevie vidieť zvyšok dávky — polovičné undo by
        // odtrhlo časť importu a porušilo podmienku 3 karty („nie odtrhnúť
        // polovicu“). REST `POST .../import/undo` je jediné dvere.
        "import_undo" => {
            return Err(ModuleOpError::new(
                "import_undo_ws_unsupported: import_undo sa posiela cez REST \
                 POST /m/finance/books/<book>/import/undo (dávka sa rusi naraz, \
                 nie po jednej operacii z WS)",
            ));
        }
        // **WI 389 MR1 (rozhodnutie director-a #6783):** `book_rate_upsert`
        // cez WS odmietame menovitým kódom — precedent `import_undo_ws_
        // unsupported` vyššie. Dôvod je **dávková sémantika**: kurzy píše
        // import MMEX (REST commit) a undo dávky ich odstraňuje naraz; WS
        // frame jedna operácia zvyšok dávky nevidí. MR1 nemá iného
        // produkčného producenta — ručný WS zápis by bol druhá cesta k tej
        // istej hodnote bez davkovej kompenzácie.
        "book_rate_upsert" => {
            return Err(ModuleOpError::new(
                "book_rate_ws_unsupported: book_rate_upsert pochádza z importu MMEX \
                 (REST POST /m/finance/books/<book>/import/commit); WS jedna \
                 operácia dávku nevidí a undo by odtrhlo polovicu",
            ));
        }
        t if accounts::is_account_op(t)
            || tags::is_tag_op(t)
            || payees::is_payee_op(t)
            || payee_rules::is_rule_op(t)
            || categories::is_category_op(t)
            || fields::is_field_op(t)
            || attachments::is_attachment_op(t)
            || plans::is_plan_op(t)
            || budgets::is_budget_op(t)
            || invoices::is_invoice_op(t)
            || projects::is_project_op(t)
            || expenses::is_expense_op(t)
            || payment_pairing::is_payment_link_op(t)
            || book_setting::is_book_setting_op(t)
            // **WI 349 (F18k rez 1):** `asset_*` patria do tohto zoznamu, nie
            // len do `gate_op`. Toto je **druhá polovica** tej istej brány:
            // WS sem privádza rodiny, ktoré majú ísť do `gate_op`, a rodina,
            // ktorá tu chýba, padne na `other` ako `neznamy typ` — teda
            // odmietnutie s iným dôvodom, než dáva rolová brána. (Chytol to
            // test `wi349_feed_fin_asset_zmeni_sucet`: priamy
            // `parse_op`+`gate_op` prešiel, WS `asset_create` nie.)
            || assets::is_asset_op(t)
            // **WI 350 (F18l rez 1 krok 2):** tá istá pascia pre investície —
            // `investments::is_investment_op` musí stáť tu **aj** v
            // `gate_op`. Karta meria obe polovice samostatným testom
            // (`wi350_ziaden_investicny_op_neskonci_v_fallbacku`,
            // `wi350_ws_cesta_nepoveda_neznamy_typ`).
            || investments::is_investment_op(t)
            // **WI 532 (D-100 #6414):** bločky k výdavkom — tá istá pascia
            // ako pri `asset_*`/investíciách: rodina musí byť v tomto
            // zozname **aj** v `gate_op`, inak WS cesta padne na `other`
            // ako `neznamy typ` skôr, než ju rolová brána stihne odmietnuť
            // (chyba, ktorú merajú `wi349`/`wi350`; chytol ju test
            // `wi532_idempotencia_replay_a_kolizia`).
            || expense_attachments::is_expense_attachment_op(t)
        => {
            // **WI 90 (cross-book prevod):** `txn_transfer` potrebuje **dva**
            // záznamy (jeden do každého ledger kanála) v jednej transakcii.
            // WS jadro pripája **jeden záznam na frame** (`ws.rs`, `process_record`)
            // a tento rez ho meniť nebude — preto WS prichádzajúci prevod
            // odmietame hlasným kódom, nie tichým jednonohým zápisom. Idempotentný
            // replay už aplikovanej operácie sem nedosiahne (kontrola `applied`
            // beží skôr) — replay nič nemení, to je v poriadku.
            if op.op_type == "txn_transfer" {
                return Err(ModuleOpError::new(
                    "transfer_ws_unsupported: txn_transfer sa posiela cez REST \
                     POST /m/finance/books/<book>/transfers (WS nepripoji dva \
                     zaznamy na frame)",
                ));
            }
            // **WI 441 (rez 3, podmienka 4 rozhodnutia B) → WI 470:**
            // `txn_delete` na nohe prevodu **v tej istej knihe aj cross-book**.
            // REST od WI 441 posiela kôš aj obnovu páru ako **dva**
            // `txn_delete` v jednej transakcii (`rest_accounts::
            // submit_pair_delete`); WI 470 rozšírila tú istú semantiku na
            // cross-book pár — dva záznamy, každý v kanáli svojej knihy.
            // WS jadro pripája **jeden záznam na frame** (`ws.rs::
            // process_record`) a partnerovu nohu zaň neposlalo — polovičný
            // kôš aj polovičná obnova sú ten istý fantóm (peniaze z ničoho),
            // ktorému rozhodnutie B zavrelo dvere. Odmietame **existujúcim**
            // kódom `transfer_ws_unsupported` (D-126: nový kód nevzniká —
            // dôvod je ten istý: WS nepripojí dva záznamy na frame), pre
            // nohu s väzbovým párom v tej istej knihe **aj** cross-book
            // (rozhodnutie #5373 bod 4). Pôvodný text tvrdil, že cross-book
            // noha WS prechádza ďalej — to bola presne tá jedna noha bez
            // partnera, ktorú WI 470 mazať nedovoľuje; merané testom
            // `wi470_ws_txn_delete_na_cross_book_nohy_odmietnuty`.
            if op.op_type == "txn_delete" {
                if let Some(tx_id) = op.data.get("tx_id").and_then(Value::as_str) {
                    if transfer_link::has_transfer_pair_leg(conn, &op.book_id, tx_id)
                        .map_err(|e| ModuleOpError::new(e.to_string()))?
                    {
                        return Err(ModuleOpError::new(
                            "transfer_ws_unsupported: txn_delete nohy prevodu \
                             (väzbový pár v tej istej knihe aj cross-book) sa \
                             posiela cez REST DELETE/POST \
                             /m/finance/books/<book>/transactions/<tx> \
                             (WS nepripoji dva zaznamy na frame, par ide do \
                             koska a spat naraz)",
                        ));
                    }
                }
            }
            // **WI 396 (rozhodnutie #4694, B) → WI 422 (#4889):** stráž kľúča
            // `undo_of` nad `budget_delete`/`plan_delete`. Pravidlo aj dôvod sú
            // pri [`reject_user_undo_of`]; tu je **WS** volanie, REST volá tú
            // istú funkciu v `rest_accounts::submit_core`. Kód ostáva
            // `import_undo_ws_unsupported` — správanie WS sa týmto MR nemení.
            reject_user_undo_of(&op, "ws")?;
            // rola (doc 1018 §4), existencia, nemennosť typu, unikatný názov
            // a zámok výpisu D-43 — všetko v `gate_op`, ktorú volá aj REST
            gate_op(conn, &op, &to_hex(author_account), book.is_some(), limits)?;
        }
        other => {
            return Err(ModuleOpError::new(format!("fin.op: neznamy typ '{other}'")));
        }
    }
    Ok(op)
}

fn book_currency_scale(conn: &Connection, book_id: &str) -> Result<u8, ModuleOpError> {
    conn.query_row(
        "SELECT currency_scale FROM fin_book WHERE book_id = ?1",
        params![book_id],
        |row| Ok(row.get::<_, i64>(0)? as u8),
    )
    .map_err(|_| ModuleOpError::new("book_not_found: kniha neexistuje"))
}

/// Ak operácia nesie `amount`, kontroluj ju voči škále meny knihy.
fn check_amount_data(op: &FinOp, scale: u8) -> Result<(), ModuleOpError> {
    if let Some(amount) = op.data.get("amount").and_then(Value::as_str) {
        check_amount_scale(amount, scale)?;
    }
    Ok(())
}

/// Autor musí mať v knihe rolu, ktorá smie vykonať `action` — verdikt dáva
/// **výhradne** matica [`role_allows`] (jediný zdroj pravdy WS aj REST).
/// Inak `not_member` (nie je člen) alebo dôvod podľa akcie (`not_manager`
/// pre správu, `not_owner` pre prevod vlastníctva).
fn require_role(
    conn: &Connection,
    book_id: &str,
    account: &[u8; 32],
    action: &str,
    reason: &str,
) -> Result<(), ModuleOpError> {
    let have = member_role(conn, book_id, &to_hex(account))
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    match have.as_deref() {
        None => Err(ModuleOpError::new("not_member: nie si clenom knihy")),
        Some(r) if role_allows(r, action) => Ok(()),
        Some(r) => Err(ModuleOpError::new(format!(
            "{reason}: rola {r} nesmie {action}"
        ))),
    }
}

// --- REST ------------------------------------------------------------------

pub(crate) struct Caller {
    pub(crate) account: [u8; 32],
    /// Serverová rola z `account_role` (0 člen, 1 moderátor, 2 admin) —
    /// ten istý zdroj ako `api::Actor::role`; rozhoduje [`require_admin`].
    pub(crate) role: u8,
}

pub(crate) fn caller(store: &Store, headers: &HeaderMap) -> Result<Caller, ApiError> {
    let account = session_account(store, bearer_token(headers).as_deref())?;
    let (role, _perms, status) = store
        .account_role(&account)?
        .ok_or_else(|| ApiError::unauthorized(MSG_ACCOUNT_NOT_FOUND))?;
    if status != 0 {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "ucet nie je aktivny — caka na schvalenie",
            "account_inactive",
        ));
    }
    Ok(Caller { account, role })
}

/// Admin-gate modulových routov — **rovnaký vzor** ako uzlové `/admin/*`
/// koncovky (`api::require_admin`, api.rs:1878): `role == 2` prechádza,
/// inak **403** so strojovým kódom `admin_required` a tou istou frázou.
/// Pending účet rieši už [`caller`] (409 `account_inactive`) — modul si
/// drží svoju zdokumentovanú slovnú zásobu chýb; kód `admin_required` je
/// ten istý ako zvyšok API. Review MR !70 (WI 136): import ECB kurzov
/// píše do globálnej tabuľky shared pre všetky knihy, preto admin-only.
pub(crate) fn require_admin(who: &Caller) -> Result<(), ApiError> {
    if who.role == 2 {
        Ok(())
    } else {
        Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "operacia vyzaduje admina",
            "admin_required",
        ))
    }
}

/// Kniha existuje a volajúci je člen → hex account id; inak 404
/// `book_not_found` (existenciu cudzej knihy netvrdíme ani nepopierame).
fn member_of(store: &Store, book_id: &str, account: &[u8; 32]) -> Result<Option<String>, ApiError> {
    if !is_uuid(book_id) {
        return Err(ApiError::not_found("kniha neexistuje"));
    }
    let conn = store.read_conn();
    let account_hex = to_hex(account);
    // **WI 539 (D-64, podmienka 1 rozhodnutia #6508):** expirovaný prístup
    // → hlasný `access_expired` (403 so strojovým kódom), nie tichá rolová
    // odmietacia veta a nie 404. Toto je spoločná brána REST čítania aj
    // správy (`require_member`/`require_manager`/`require_owner` stoja na
    // `member_of`), takže expirovaný člen nedostane ani reads, ani writes.
    // Gate číta hodiny tu (doména nevidí hodiny); hranica je `now >=
    // valid_until` = expirované ([`is_access_expired`], exkluzívny koniec).
    if let Some(vu) = member_valid_until(conn, book_id, &account_hex).map_err(ApiError::from)? {
        if is_access_expired(vu, now_millis()) {
            return Err(ApiError::coded(
                StatusCode::FORBIDDEN,
                format!("clensky pristup k knihe vyprsal (valid_until {vu} epoch ms)"),
                "access_expired",
            ));
        }
    }
    let role = member_role(conn, book_id, &account_hex).map_err(ApiError::from)?;
    Ok(role)
}

fn require_member(store: &Store, book_id: &str, account: &[u8; 32]) -> Result<String, ApiError> {
    member_of(store, book_id, account)?
        .ok_or_else(|| ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found"))
}

/// Prevod vlastníctva: len Vlastník (§4) — inak 403 `not_owner`.
fn require_owner(store: &Store, book_id: &str, account: &[u8; 32]) -> Result<(), ApiError> {
    let role = require_member(store, book_id, account)?;
    if !role_allows(&role, "owner_transfer") {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "vyzaduje sa rola owner",
            "not_owner",
        ));
    }
    Ok(())
}

/// §4: správa knihy (nastavenia, členstvo) patrí Vlastníkovi aj Správcovi;
/// Účtovník/Člen/Čitateľ dostanú 403 `not_manager` (nový strojový dôvod
/// matice — nie `not_owner`, lebo Správca ownerom nie je a právo má).
/// `action` je kľúč matice (`settings_update`/`member_add`/`member_remove`).
pub(crate) fn require_manager(
    store: &Store,
    book_id: &str,
    account: &[u8; 32],
    action: &str,
) -> Result<(), ApiError> {
    let role = require_member(store, book_id, account)?;
    if !role_allows(&role, action) {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            format!("rola {role} nesmie {action}"),
            "not_manager",
        ));
    }
    Ok(())
}

pub(crate) fn store_err(e: StoreError) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// Priamy rusqlite error z `prepare`/`query` (cez `read_conn`, nie cez
/// `Store` metódu) — ten istý pohľad ako `store_err`.
fn db_err(e: rusqlite::Error) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn ping() -> Json<Value> {
    Json(json!({
        "pong": true,
        "module": FIN_ID,
        "api": FINANCE.api_version(),
        "version": FINANCE.version(),
        "projection_version": FIN_PROJECTION_VERSION,
    }))
}

/// Telo `POST /m/finance/books`.
#[derive(Debug, Deserialize)]
pub struct NewBook {
    pub name: String,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub settings: Option<Value>,
}

/// `POST /m/finance/books` — vytvor knihu: ledger kanál + `book_create`
/// fin.op (podpísaný uzlom, `by` = volajúci) + projekcia, všetko v
/// **jednej transakcii** (D-35). Uzol píše operáciu cez
/// `append_node_record_in` — rovnaký vzor ako audity F14a/F14c: REST
/// cesty nemajú device kľúč klienta, autor logu je operačný kľúč uzla a
/// konanie účtu nesie pole `by` (F14c precedent).
async fn create_book(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Json(req): Json<NewBook>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::bad_request("name je povinny (max 100 znakov)"));
    }
    let template = req.template.as_deref().unwrap_or("empty");
    if !TEMPLATES.contains(&template) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "template je len empty | family | business",
            "invalid_template",
        ));
    }
    let lang = req.lang.as_deref().unwrap_or("sk");
    if !LANGS.contains(&lang) {
        return Err(ApiError::bad_request("lang je len sk | en | de"));
    }
    let settings_v = req.settings.clone().unwrap_or(Value::Object(Map::new()));
    // **WI 275 (D-75):** Live validácia pred appendom — vlastná mena bez
    // `currency_scale` je 400 s hlavičkou `currency_scale_unknown:`, nie
    // tichá dvojtka v `fin_book.currency_scale`.
    let settings =
        Settings::from_data(&settings_v, ParseMode::Live).map_err(ApiError::bad_request)?;

    let mut store = lock(&st.store);
    let who = caller(&store, &headers)?;
    let book_id = uuid_v4();
    let op_id = uuid_v4();
    let ts = now_secs() as i64;
    let data = json!({
        "name": name,
        "template": template,
        "lang": lang,
        "settings": settings.json(),
        "categories": categories_json(template, lang, &book_id),
    });
    let op_json = json!({
        "op_id": op_id,
        "type": "book_create",
        "book_id": book_id,
        "ts": ts,
        "by": to_hex(&who.account),
        "data": data,
    })
    .to_string();

    let (channel, env) = store
        .transactional(|tx| {
            let ch = Store::create_channel_in(
                tx,
                &format!("{LEDGER_PREFIX}{book_id}"),
                ChannelKind::Ledger,
                Some(&who.account),
                true,
            )?;
            let payload = Payload::FinOp {
                op: op_json.clone(),
            };
            let env = Store::append_node_record_in(tx, &ch.id, &payload)?;
            let parsed = parse_op(&op_json).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            Ok((ch, env))
        })
        .map_err(|e| {
            if matches!(e, StoreError::ChannelNameTaken(_)) {
                ApiError::coded(StatusCode::CONFLICT, "kniha uz existuje", "book_exists")
            } else {
                store_err(e)
            }
        })?;

    let book = book_row(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "kniha vytvorena, projekcia ju neobsahuje",
        )
    })?;
    let meta = projection_meta(store.read_conn(), &book_id)?;
    tracing::info!(
        book = %name,
        book_id = %book_id,
        channel = %to_hex(&channel.id),
        op_hash = %to_hex(env.hash().as_slice()),
        "kniha vytvorena (F18a)"
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "book": book,
            "channel": to_hex(&channel.id),
            "projection_version": meta.as_ref().map(|m| m.0),
            "checksum": Some(book_checksum(store.read_conn(), &book_id)?),
            // D-59: či cache bola teplá uz pred tymto readom — test to straze
            "checksum_cache_hit": meta.as_ref().map(|m| m.2 == m.0 && !m.1.is_empty()),
            "categories": categories_rows(store.read_conn(), &book_id)?,
        })),
    ))
}

/// Dotaz na zoznam kníh: kľúčové stránkovanie (F18c vzor — row-value
/// keyset, nie OFFSET): `?after=<name>&after_id=<book_id>&limit=`.
#[derive(Debug, Deserialize)]
pub struct BooksQuery {
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    after_id: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

/// `GET /m/finance/books` — len knihy, kde je volajúci člen.
async fn list_books(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Query(q): Query<BooksQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let after = q.after.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let account_hex = to_hex(&who.account);
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT b.book_id, b.name, b.template, b.currency, b.version \
         FROM fin_book b JOIN fin_member m ON m.book_id = b.book_id AND m.public_key_hex = ?1 \
         WHERE (?2 = '' OR (b.name, b.book_id) > (?2, ?3)) \
         ORDER BY b.name, b.book_id LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![account_hex, after, after_id, limit as i64], |row| {
            Ok(json!({
                "book_id": row.get::<_, String>(0)?,
                "name": row.get::<_, String>(1)?,
                "template": row.get::<_, String>(2)?,
                "currency": row.get::<_, String>(3)?,
                "version": row.get::<_, i64>(4)?,
            }))
        })
        .map_err(db_err)?;
    let books = rows.collect::<Result<Vec<_>, _>>().map_err(db_err)?;
    Ok(Json(json!({ "books": books, "limit": limit })))
}

/// `GET /m/finance/books/{b}` — meta + projekcia (verzia, checksum) +
/// kategórie + channel id pre WS dobehnutie. Len člen (404 inak).
async fn get_book(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    let book = book_row(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    let meta = projection_meta(store.read_conn(), &book_id)?;
    let channel = book_channel_id(store.read_conn(), &book_id)?;
    Ok(Json(json!({
        "book": book,
        "channel": channel.as_ref().map(|c| to_hex(c)),
        "projection_version": meta.as_ref().map(|m| m.0),
        "checksum": Some(book_checksum(store.read_conn(), &book_id)?),
        "checksum_cache_hit": meta.as_ref().map(|m| m.2 == m.0 && !m.1.is_empty()),
        "categories": categories_rows(store.read_conn(), &book_id)?,
    })))
}

/// `GET /m/finance/books/{b}/settings` — nastavenia knihy (len člen).
async fn get_settings(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    let book = book_row(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    Ok(Json(json!({
        "book_id": book_id,
        "version": book["version"],
        "settings": json!({
            "currency": book["currency"],
            "currency_scale": book["currency_scale"],
            "fiscal_year_start_day": book["fiscal_year_start_day"],
            "fiscal_year_start_month": book["fiscal_year_start_month"],
            "date_format": book["date_format"],
            "category_separator": book["category_separator"],
            "default_txn_status": book["default_txn_status"],
            "trash_retention_days": book["trash_retention_days"],
        }),
    })))
}

/// Telo `PUT .../settings` — optimistic locking: `expected_version` je
/// povinné (D-35: zmysluplné pri kombinácii s `op_id` — replay sa nesmie
/// tváriť ako conflict, lebo `op_id` bol aplikovaný už skôr).
#[derive(Debug, Deserialize)]
pub struct SettingsUpdate {
    pub expected_version: i64,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub currency_scale: Option<u64>,
    #[serde(default)]
    pub fiscal_year_start_day: Option<u64>,
    #[serde(default)]
    pub fiscal_year_start_month: Option<u64>,
    #[serde(default)]
    pub date_format: Option<String>,
    #[serde(default)]
    pub category_separator: Option<String>,
    #[serde(default)]
    pub default_txn_status: Option<String>,
    #[serde(default)]
    pub trash_retention_days: Option<u64>,
}

/// `PUT /m/finance/books/{b}/settings` — owner alebo manager (§4). Zmena =
/// `book_settings_update` fin.op + projekcia v jednej transakcii.
async fn update_settings(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<SettingsUpdate>,
) -> Result<Json<Value>, ApiError> {
    let mut store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_manager(&store, &book_id, &who.account, "settings_update")?;
    let account_hex = to_hex(&who.account);

    // replay: op_id uz aplikovany by spadol na expected_version — REST
    // generuje op_id alt, preto replay nastava len pri WS; tu staci
    // porovnat verziu (409 expected_version je spravna semantika).
    let current = book_row(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    let version = current["version"].as_i64().unwrap_or(0);
    if req.expected_version != version {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            format!(
                "kniha je na verzii {version}, cakana {expected}",
                expected = req.expected_version
            ),
            "expected_version",
        ));
    }
    // zluc aktualne nastavenia s telom dopytu — operacia nesie **uplne**
    // nastavenia (projekcia je čistá funkcia, nedotknuté polia sa prepisujú
    // tou istou hodnotou)
    let mut merged = Map::new();
    let currency_changed = req.currency.is_some();
    let scale_declared = req.currency_scale.is_some();
    for k in [
        "currency",
        "currency_scale",
        "fiscal_year_start_day",
        "fiscal_year_start_month",
        "date_format",
        "category_separator",
        "default_txn_status",
        "trash_retention_days",
    ] {
        merged.insert(k.to_string(), current[k].clone());
    }
    if let Some(v) = req.currency {
        merged.insert("currency".into(), json!(v));
    }
    if let Some(v) = req.currency_scale {
        merged.insert("currency_scale".into(), json!(v));
    }
    if let Some(v) = req.fiscal_year_start_day {
        merged.insert("fiscal_year_start_day".into(), json!(v));
    }
    if let Some(v) = req.fiscal_year_start_month {
        merged.insert("fiscal_year_start_month".into(), json!(v));
    }
    if let Some(v) = req.date_format {
        merged.insert("date_format".into(), json!(v));
    }
    if let Some(v) = req.category_separator {
        merged.insert("category_separator".into(), json!(v));
    }
    if let Some(v) = req.default_txn_status {
        merged.insert("default_txn_status".into(), json!(v));
    }
    if let Some(v) = req.trash_retention_days {
        merged.insert("trash_retention_days".into(), json!(v));
    }
    // ak mena mení a klient nedeklaroval škálu, **nesmie** dedičiť starú
    // škálu z predchádzajúcej meny — inak by EUR(scale 2) → JPY padlo na
    // konflikte ISO škály. Bez deklarácie škálu určuje nová mena.
    if currency_changed && !scale_declared {
        merged.remove("currency_scale");
    }
    let merged_v = Value::Object(merged.clone());
    // validácia zlúčených nastavení skôr, než appendneme operáciu (400,
    // nie 500 z projekcie); hodnoty samé ponesie `op` v `merged`
    // **WI 275 (D-75):** Live validácia zlúčených nastavení — ak mena mení
    // a klient nedeklaroval škálu, merged nemá `currency_scale` a neznáma
    // mena padá na `currency_scale_unknown` (400), nie tichá 2.
    let _settings =
        Settings::from_data(&merged_v, ParseMode::Live).map_err(ApiError::bad_request)?;

    let channel = book_channel_id(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    let op_json = json!({
        "op_id": uuid_v4(),
        "type": "book_settings_update",
        "book_id": book_id,
        "ts": now_secs() as i64,
        "by": account_hex,
        "expected_version": req.expected_version,
        "data": { "settings": Value::Object(merged) },
    })
    .to_string();
    let op_for_apply = op_json.clone();
    store
        .transactional(|tx| {
            let payload = Payload::FinOp { op: op_json };
            let env = Store::append_node_record_in(tx, &channel, &payload)?;
            let parsed = parse_op(&op_for_apply).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            Ok(())
        })
        .map_err(store_err)?;
    let book = book_row(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    Ok(Json(json!({ "book": book })))
}

/// `GET /m/finance/books/{b}/members` — členovia (len člen).
async fn list_members(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_member(&store, &book_id, &who.account)?;
    let mut stmt = store
        .read_conn()
        .prepare(
            // **WI 539:** `valid_until` cestuje aj v výpise členov — FE 540
            // (kontrakt len cez bot sync, D-151) potrebuje vidieť, kedy
            // prístup platí; `null` = natrvalo (legacy).
            "SELECT public_key_hex, role, valid_until FROM fin_member WHERE book_id = ?1 ORDER BY role, public_key_hex",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .map_err(db_err)?;
    let mut members = Vec::new();
    for r in rows {
        let (hex, role, valid_until) = r.map_err(db_err)?;
        let username = from_hex(&hex).filter(|b| b.len() == 32).and_then(|b| {
            let mut a = [0u8; 32];
            a.copy_from_slice(&b);
            store
                .account_by_id(&a)
                .ok()
                .flatten()
                .map(|acc| acc.username)
        });
        members.push(json!({
            "account_hex": hex,
            "username": username,
            "role": role,
            "valid_until": valid_until,
        }));
    }
    Ok(Json(json!({ "book_id": book_id, "members": members })))
}

/// Telo `POST .../members` — pridaj člena (owner alebo manager).
#[derive(Debug, Deserialize)]
pub struct AddMember {
    pub account: String,
    #[serde(default)]
    pub role: Option<String>,
    /// **WI 539 (D-100 OK #6508):** voliteľný časovo obmedzený prístup —
    /// `valid_until` v **epoch ms** (integer ≥ 0; D-68: žiadne desatinné
    /// miesta). Absencia/`null` = natrvalo (legacy). Neinteger alebo
    /// záporná hodnota → 400 `member_valid_until_invalid` (D-64), nie
    /// serdeova generická chyba a nie tiché NULL. Typ `Value` preto,
    /// aby validácia prebehla v handleri s menovaným kódom.
    #[serde(default)]
    pub valid_until: Option<Value>,
}

/// `POST /m/finance/books/{b}/members` — owner **alebo manager** (§4);
/// rola `manager | accountant | member | reader` (legacy aliasy
/// `editor`/`viewer` sa normalizujú na `member`/`reader`; `owner` sa
/// prevádza cez `owner-transfer`). Zmena = `member_add` fin.op.
///
/// **WI 539 (D-100 OK #6508):** voliteľné `valid_until` (epoch ms) —
/// časovo obmedzený prístup (rola Účtovník a nižšie). **Predĺženie** =
/// tá istá ruta znova s novým `valid_until` (upsert roly; bez
/// `valid_until` ostáva `already_member`). **Odobratie** = `DELETE
/// .../members/{acct}` alebo `valid_until` do minulosti (potom gate
/// vracia hlasný `access_expired`, nie tiché 403). Kto udeľuje: tá istá
/// rolová brána `require_manager` (owner/manager) — **sebapredĺženie
/// člena** (rola `member`/`reader`/`accountant`) brána odmietne `not_
/// manager`; explicitný test `wi539_sebapredlzenie_*`.
async fn add_member(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<AddMember>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_manager(&store, &book_id, &who.account, "member_add")?;
    // **WI 539:** rola je voliteľná aj na vstupe — nový člen bez kľúča
    // dostáva legacy default `reader` (pôvodné správanie), **predĺženie**
    // existujúceho člena bez kľúča ale nesmie poslať rolu do op-u:
    // `apply_member_add` mení rolu len pri explicitnom kľúči `role`, inak
    // by defaultná normalizácia na `reader` ticho znížila rolu (napr.
    // účtovníka).
    let role_req = req.role.as_deref().map(canonical_role);
    if let Some(r) = role_req {
        if !ASSIGNABLE_ROLES.contains(&r) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "role je len manager | accountant | member | reader (alias editor | viewer)",
                "invalid_role",
            ));
        }
    }
    // **WI 539:** validácia `valid_until` — hlasný kód (D-64), nie tiché
    // NULL: integer ≥ 0 (epoch ms). Desatinné miesta ani reťazec odmietni.
    let valid_until = match req.valid_until {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(n) if n >= 0 => Some(n),
            _ => {
                return Err(ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "valid_until musi byt nezaporny integer (epoch ms)",
                    "member_valid_until_invalid",
                ))
            }
        },
    };
    let target = store.resolve_account(req.account.trim())?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            MSG_ACCOUNT_NOT_FOUND,
            "account_not_found",
        )
    })?;
    let member_hex = to_hex(&target.id);
    let existing_role = member_role(store.read_conn(), &book_id, &member_hex).map_err(store_err)?;
    if let Some(existing_role) = &existing_role {
        if valid_until.is_none() {
            // bez `valid_until` sa správanie nemení — duplicate ostáva
            // `already_member` (spätná kompatibilita starých klientov).
            return Err(ApiError::coded(
                StatusCode::CONFLICT,
                "ucet uz je clenom knihy",
                "already_member",
            ));
        }
        // **WI 539 (predĺženie):** owner sa nedotýka nikto — rovnaká
        // ochrana ako `member_remove` (manager nesiahne na ownera,
        // vlastný owner je `owner_immutable`).
        if canonical_role(existing_role) == "owner" {
            if target.id == who.account {
                return Err(ApiError::coded(
                    StatusCode::CONFLICT,
                    "owner sa neda menit ani predlzyovat — pouzi owner-transfer",
                    "owner_immutable",
                ));
            }
            return Err(ApiError::coded(
                StatusCode::CONFLICT,
                "spravca nesmie menit ani predlzyovat ownera",
                "cannot_touch_owner",
            ));
        }
    }
    let channel = book_channel_id(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    // **WI 539:** `valid_until` cestuje v op-e len vtedy, keď ho volajúci
    // zadal — staré opy bez kľúča sa replajujú ako legacy NULL. Rolu
    // posiela len explicitne (predĺženie bez kľúča zachová rolu; nový
    // člen bez kľúča dostáva legacy default `reader`).
    let mut data = json!({ "member_hex": member_hex });
    let effective_role = match role_req {
        Some(r) => {
            data["role"] = json!(r);
            r
        }
        None => match &existing_role {
            Some(er) => canonical_role(er),
            None => {
                data["role"] = json!("reader");
                "reader"
            }
        },
    };
    if let Some(vu) = valid_until {
        data["valid_until"] = json!(vu);
    }
    let op_json = json!({
        "op_id": uuid_v4(),
        "type": "member_add",
        "book_id": book_id,
        "ts": now_secs() as i64,
        "by": to_hex(&who.account),
        "data": data,
    })
    .to_string();
    let op_for_apply = op_json.clone();
    store
        .transactional(|tx| {
            let payload = Payload::FinOp { op: op_json };
            let env = Store::append_node_record_in(tx, &channel, &payload)?;
            let parsed = parse_op(&op_for_apply).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            Ok(())
        })
        .map_err(store_err)?;
    let mut resp = json!({
        "book_id": book_id,
        "account_hex": to_hex(&target.id),
        "username": target.username,
        "role": effective_role,
    });
    if let Some(vu) = valid_until {
        resp["valid_until"] = json!(vu);
    }
    Ok((StatusCode::CREATED, Json(resp)))
}

/// `DELETE /m/finance/books/{b}/members/{acct}` — odoberi člena (owner
/// **alebo manager**, §4; manager nesiahne na ownera — `cannot_touch_owner`,
/// vlastné odomocnenie ownera je `owner_immutable`, odísť môže manager).
/// `{acct}` = username alebo hex id.
async fn remove_member(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, acct)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let mut store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_manager(&store, &book_id, &who.account, "member_remove")?;
    let target = store.resolve_account(acct.trim())?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            MSG_ACCOUNT_NOT_FOUND,
            "account_not_found",
        )
    })?;
    let member_hex = to_hex(&target.id);
    let target_role = member_role(store.read_conn(), &book_id, &member_hex)
        .map_err(store_err)?
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::CONFLICT,
                "ucet nie je clenom knihy",
                "not_member_target",
            )
        })?;
    if canonical_role(&target_role) == "owner" {
        if target.id == who.account {
            return Err(ApiError::coded(
                StatusCode::CONFLICT,
                "owner sa neda odomocnit — pouzi owner-transfer",
                "owner_immutable",
            ));
        }
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "spravca nesmie odomocnit ownera",
            "cannot_touch_owner",
        ));
    }
    let channel = book_channel_id(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    let op_json = json!({
        "op_id": uuid_v4(),
        "type": "member_remove",
        "book_id": book_id,
        "ts": now_secs() as i64,
        "by": to_hex(&who.account),
        "data": { "member_hex": member_hex },
    })
    .to_string();
    let op_for_apply = op_json.clone();
    store
        .transactional(|tx| {
            let payload = Payload::FinOp { op: op_json };
            let env = Store::append_node_record_in(tx, &channel, &payload)?;
            let parsed = parse_op(&op_for_apply).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            Ok(())
        })
        .map_err(store_err)?;
    Ok(Json(
        json!({ "book_id": book_id, "removed": to_hex(&target.id) }),
    ))
}

/// Telo `POST .../owner-transfer` — komu patrí kniha.
#[derive(Debug, Deserialize)]
pub struct TransferOwner {
    pub account: String,
}

/// `POST /m/finance/books/{b}/owner-transfer` — **len owner** (§4: prevod
/// vlastníctva nie je právomoc Správcu). Cieľ musí byť člen; bývalý owner
/// zostáva ako `manager` (rozhodnutie dokumentované pri `apply_owner_transfer`).
/// Zmena = `owner_transfer` fin.op.
async fn transfer_owner(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<TransferOwner>,
) -> Result<Json<Value>, ApiError> {
    let mut store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_owner(&store, &book_id, &who.account)?;
    let target = store.resolve_account(req.account.trim())?.ok_or_else(|| {
        ApiError::coded(
            StatusCode::NOT_FOUND,
            MSG_ACCOUNT_NOT_FOUND,
            "account_not_found",
        )
    })?;
    let member_hex = to_hex(&target.id);
    if member_role(store.read_conn(), &book_id, &member_hex)
        .map_err(store_err)?
        .is_none()
    {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "ciel nie je clenom knihy",
            "not_member_target",
        ));
    }
    if target.id == who.account {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "owner uz je ownerom (prevod na seba je no-op)",
            "owner_self_transfer",
        ));
    }
    let channel = book_channel_id(store.read_conn(), &book_id)?.ok_or_else(|| {
        ApiError::coded(StatusCode::NOT_FOUND, "kniha neexistuje", "book_not_found")
    })?;
    let op_json = json!({
        "op_id": uuid_v4(),
        "type": "owner_transfer",
        "book_id": book_id,
        "ts": now_secs() as i64,
        "by": to_hex(&who.account),
        "data": { "member_hex": member_hex },
    })
    .to_string();
    let op_for_apply = op_json.clone();
    store
        .transactional(|tx| {
            let payload = Payload::FinOp { op: op_json };
            let env = Store::append_node_record_in(tx, &channel, &payload)?;
            let parsed = parse_op(&op_for_apply).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            Ok(())
        })
        .map_err(store_err)?;
    Ok(Json(json!({
        "book_id": book_id,
        "new_owner_hex": member_hex,
        "previous_owner_hex": to_hex(&who.account),
        "previous_owner_role": "manager",
    })))
}

// --- unit testy modulu (bez I/O: parsovanie, meny, checksum) ---------------

/// **Len pre testy (WI 162, rozhodnutie riaditeľa #1788):** štvorica
/// operácií knihy, kde posledná je **historická operácia s konfliktom
/// `expected_version`** — v obálke je 1, v `data` je 2.
///
/// Presne tento tvar živá cesta od !78 odmieta (`expected_version_conflict`,
/// 422). Pred !78 sa verzia čítala len z obálky, takže taká operácia v
/// existujúcich logoch a archívoch je normálny stav veci — a replay ju musí
/// prijať (pravidlo v dokumentácii [`ParseMode`]).
///
/// Fixtura je **jedna**, nie dve kópie: čítajú ju testy rebuildu (tu) aj
/// test obnovy archívu (`finance_backup`), aby sa nemohli rozísť. Všetky
/// identifikátory sú fixné — testy porovnávajú kontrolný súčet, v projekcii
/// nesmie byť náhoda (D-35).
#[cfg(test)]
pub(crate) fn hist_ops_with_expected_version_conflict(book: &str, by: &str) -> Vec<String> {
    let acc = "a1b2c3d4-0000-4000-8000-a00000000001";
    let tx = "a1b2c3d4-0000-4000-8000-a00000000002";
    let op = |i: u8, t: &str, extra: Value| -> String {
        let mut m = Map::new();
        m.insert(
            "op_id".into(),
            json!(format!("f1620000-0000-4000-8000-0000000000{i:02x}")),
        );
        m.insert("type".into(), json!(t));
        m.insert("book_id".into(), json!(book));
        m.insert("ts".into(), json!(1_700_000_000i64 + i as i64));
        m.insert("by".into(), json!(by));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        Value::Object(m).to_string()
    };
    vec![
        op(
            1,
            "book_create",
            json!({"data": {
                "name": "Historicka kniha",
                "template": "empty",
                "settings": Settings::defaults().json(),
            }}),
        ),
        op(
            2,
            "account_create",
            json!({"data": {
                "account_id": acc,
                "name": "Beh",
                "type": "checking",
                "currency": "EUR",
            }}),
        ),
        op(
            3,
            "txn_create",
            json!({"data": {
                "tx_id": tx,
                "account_id": acc,
                "date": "2026-01-05",
                "amount": "10.00",
            }}),
        ),
        // **historická konfliktná op:** obálka tvrdí 1, `data` tvrdia 2
        op(
            4,
            "txn_update",
            json!({
                "expected_version": 1,
                "data": {"tx_id": tx, "amount": "11.00", "expected_version": 2},
            }),
        ),
    ]
}

/// `tx_id` z fixtúry [`hist_ops_with_expected_version_conflict`] — aby ho
/// testy nemuseli opisovať a nemohli sa preklepnúť.
#[cfg(test)]
pub(crate) const HIST_OPS_TX_ID: &str = "a1b2c3d4-0000-4000-8000-a00000000002";

/// **Testová fixtúra (WI 170, rozhodnutie riaditeľa #1788):** štvorica
/// operácií, kde tretia je **historická operácia s neznámym kľúčom** —
/// `txn_create` nesie okrem korektného `amount` aj preklep `amounte`.
///
/// Presne tento tvar živá cesta od !75 (WI 149) odmieta (`unknown_field`).
/// Pred !75 bol normálny: uzol takú operáciu prijal a uložil. V logoch a
/// archívoch uzlov, ktoré nevidíme, teda ležať môže — a replay ju musí prijať
/// (pravidlo v dokumentácii [`ParseMode`]).
///
/// Štvrtá operácia je `txn_update` bez `expected_version`, aby fixtura
/// nezkúmala dve veci naraz: testuje sa **neznámy kľúč**, nie zámok.
#[cfg(test)]
pub(crate) fn hist_ops_with_unknown_key(book: &str, by: &str) -> Vec<String> {
    let acc = "b1c2d3e4-0000-4000-8000-b00000000001";
    let tx = "b1c2d3e4-0000-4000-8000-b00000000002";
    let op = |i: u8, t: &str, extra: Value| -> String {
        let mut m = Map::new();
        m.insert(
            "op_id".into(),
            json!(format!("f1700000-0000-4000-8000-0000000000{i:02x}")),
        );
        m.insert("type".into(), json!(t));
        m.insert("book_id".into(), json!(book));
        m.insert("ts".into(), json!(1_700_001_000i64 + i as i64));
        m.insert("by".into(), json!(by));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        Value::Object(m).to_string()
    };
    vec![
        op(
            1,
            "book_create",
            json!({"data": {
                "name": "Historicka kniha 170",
                "template": "empty",
                "settings": Settings::defaults().json(),
            }}),
        ),
        op(
            2,
            "account_create",
            json!({"data": {
                "account_id": acc,
                "name": "Beh",
                "type": "checking",
                "currency": "EUR",
            }}),
        ),
        // **historická op s neznámym kľúčom:** `amount` je korektný,
        // `amounte` je kľúč, ktorý !75 pridal do odmietaných
        op(
            3,
            "txn_create",
            json!({"data": {
                "tx_id": tx,
                "account_id": acc,
                "date": "2026-02-05",
                "amount": "10.00",
                "amounte": "10.00",
            }}),
        ),
        op(
            4,
            "txn_update",
            json!({"data": {"tx_id": tx, "amount": "12.00"}}),
        ),
    ]
}

/// `tx_id` z fixtúry [`hist_ops_with_unknown_key`].
#[cfg(test)]
pub(crate) const HIST_UNKNOWN_KEY_TX_ID: &str = "b1c2d3e4-0000-4000-8000-b00000000002";

/// **Testová fixtúra (WI 61 rez 2):** trojica operácií, kde druhá je
/// **historická rozpočtová operácia s neznámym kľúčom** — `budget_set`
/// nesie okrem korektných poľí aj preklep `amunt`.
///
/// Presne tento tvar živá cesta odmieta (`unknown_field`, 422), replay a
/// restore ho musia prijať (rozhodnutie #1788) — rovnaká politika ako pri
/// [`hist_ops_with_unknown_key`], ale nad **novým typom operácie**: kto
/// zajtra sprísni validáciu rozpočtov, nesmie spätne zničiť logy, v
/// ktorých už rozpočtové operácie ležia. Tretia operácia je
/// `budget_delete` — tombstone sa prehráva bez efektu a fixtúra tak
/// nezkúma len jednu vetvu.
#[cfg(test)]
pub(crate) fn hist_ops_budget_unknown_key(book: &str, by: &str) -> Vec<String> {
    let op = |i: u8, t: &str, extra: Value| -> String {
        let mut m = Map::new();
        m.insert(
            "op_id".into(),
            json!(format!("f610b000-0000-4000-8000-0000000000{i:02x}")),
        );
        m.insert("type".into(), json!(t));
        m.insert("book_id".into(), json!(book));
        m.insert("ts".into(), json!(1_700_002_000i64 + i as i64));
        m.insert("by".into(), json!(by));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        Value::Object(m).to_string()
    };
    vec![
        op(
            1,
            "book_create",
            json!({"data": {
                "name": "Historicka kniha 61",
                "template": "empty",
                "settings": Settings::defaults().json(),
            }}),
        ),
        // **historická rozpočtová op:** všetky povinné polia korektné,
        // `amunt` je kľúč, ktorý živá cesta odmietne (`unknown_field`)
        op(
            2,
            "budget_set",
            json!({"data": {
                "budget_id": HIST_BUDGET_ID,
                "category_id": "c6100000-0000-4000-8000-c00000000001",
                "year": 2026,
                "month": 1,
                "amount": "120.00",
                "currency": "EUR",
                "amunt": "120.00",
            }}),
        ),
        op(
            3,
            "budget_delete",
            json!({"data": {"budget_id": HIST_BUDGET_ID}}),
        ),
    ]
}

/// Poradie historickej rozpočtovej operácie v fixtúre
/// [`hist_ops_budget_unknown_key`] (0-based).
#[cfg(test)]
pub(crate) const HIST_BUDGET_OP_INDEX: usize = 1;

/// `budget_id` z fixtúry [`hist_ops_budget_unknown_key`].
#[cfg(test)]
pub(crate) const HIST_BUDGET_ID: &str = "c6100000-0000-4000-8000-b00000000001";

/// index historickej operácie s neznámym kľúčom v oboch fixtúrach (0-based)
#[cfg(test)]
pub(crate) const HIST_UNKNOWN_KEY_OP_INDEX: usize = 2;

/// **Testová fixtúra (WI 59 rezu 3, rozhodnutie riaditeľa #1788 aplikované
/// na plány):** trojica, kde tretia je **historická `plan_create` s neznámym
/// kľúčom** — okrem korektných polí nesie preklep `amunt`.
///
/// Plán je `fin.op` (rez 2), takže naň platí to isté čo na `txn_create`:
/// živá cesta ho odmietne (`unknown_field`), replay (`rebuild_projection`)
/// aj **restore** (`finance_backup`) ho musím prijať — v logoch a archívoch
/// taká operácia ležať môže. Test drží aj to, že plán **nemení kontrolný
/// súčet** projekcie (apply je no-op, D-35).
#[cfg(test)]
pub(crate) fn hist_plan_op_with_unknown_key(book: &str, by: &str) -> Vec<String> {
    let acc = "c5e7f001-0000-4000-8000-c00000000001";
    let plan = "c5e7f002-0000-4000-8000-c00000000002";
    let op = |i: u8, t: &str, extra: Value| -> String {
        let mut m = Map::new();
        m.insert(
            "op_id".into(),
            json!(format!("f59c0000-0000-4000-8000-0000000000{i:02x}")),
        );
        m.insert("type".into(), json!(t));
        m.insert("book_id".into(), json!(book));
        m.insert("ts".into(), json!(1_700_002_000i64 + i as i64));
        m.insert("by".into(), json!(by));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        Value::Object(m).to_string()
    };
    vec![
        op(
            1,
            "book_create",
            json!({"data": {
                "name": "Historicka kniha plan 59",
                "template": "empty",
                "settings": Settings::defaults().json(),
            }}),
        ),
        op(
            2,
            "account_create",
            json!({"data": {
                "account_id": acc,
                "name": "Beh plan",
                "type": "checking",
                "currency": "EUR",
            }}),
        ),
        // **historická plan op s neznámym kľúčom:** `amount` je korektný,
        // `amunt` je kľúč, ktorý živá stráž `reject_unknown_keys` odmieta
        op(
            3,
            "plan_create",
            json!({"data": {
                "plan_id": plan,
                "account_id": acc,
                "frequency": "monthly",
                "day_of_month": 31,
                "amount": "1250.00",
                "currency": "EUR",
                "amunt": "1250.00",
            }}),
        ),
    ]
}

/// `plan_id` z fixtúry [`hist_plan_op_with_unknown_key`].
#[cfg(test)]
pub(crate) const HIST_PLAN_UNKNOWN_KEY_PLAN_ID: &str = "c5e7f002-0000-4000-8000-c00000000002";

/// index historickej plan operácie s neznámym kľúčom (0-based)
#[cfg(test)]
pub(crate) const HIST_PLAN_UNKNOWN_KEY_OP_INDEX: usize = 2;

/// **Testová fixtúra (WI 59, blocker 2 z review #2269):** trojica s
/// historickou `plan_create` v **inej mene**, než je mena účtu — EUR
/// účet, CZK plán. Taký záznam reálne leží v logoch kníh založených
/// pred !107 (stráž `plan_currency` v bráne vtedy nebola). Replay,
/// rebuild aj restore ho MUSIA prijať (#1788), ale scheduler (`run_due`)
/// z neho NESMIE generovať — mena sa pri generovaní porovnáva s menou
/// účtu a nezhoda je chybový záznam `plan_currency`, nič viac.
#[cfg(test)]
pub(crate) fn hist_plan_op_wrong_currency(book: &str, by: &str) -> Vec<String> {
    let acc = "c5e7f003-0000-4000-8000-c00000000003";
    let plan = "c5e7f004-0000-4000-8000-c00000000004";
    let op = |i: u8, t: &str, extra: Value| -> String {
        let mut m = Map::new();
        m.insert(
            "op_id".into(),
            json!(format!("f59d0000-0000-4000-8000-0000000000{i:02x}")),
        );
        m.insert("type".into(), json!(t));
        m.insert("book_id".into(), json!(book));
        m.insert("ts".into(), json!(1_700_003_000i64 + i as i64));
        m.insert("by".into(), json!(by));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        Value::Object(m).to_string()
    };
    vec![
        op(
            1,
            "book_create",
            json!({"data": {
                "name": "Kniha plan zla mena 59",
                "template": "empty",
                "settings": Settings::defaults().json(),
            }}),
        ),
        op(
            2,
            "account_create",
            json!({"data": {
                "account_id": acc,
                "name": "Beh EUR",
                "type": "checking",
                "currency": "EUR",
            }}),
        ),
        // **historická plan op spred !107:** menová nezhoda, ktorú vtedy
        // brána nepoznala — účet EUR, plán CZK
        op(
            3,
            "plan_create",
            json!({"data": {
                "plan_id": plan,
                "account_id": acc,
                "frequency": "monthly",
                "day_of_month": 31,
                "amount": "100.00",
                "currency": "CZK",
            }}),
        ),
    ]
}

/// `plan_id` z fixtúry [`hist_plan_op_wrong_currency`].
#[cfg(test)]
pub(crate) const HIST_PLAN_WRONG_CURRENCY_PLAN_ID: &str = "c5e7f004-0000-4000-8000-c00000000004";


#[cfg(test)]
mod tests {
    use super::*;

    /// **Brána ladice (D-62).** Čísla migrácií musia byť presne
    /// `1..=FIN_SCHEMA_VERSION`. Toto je priama poistka otvoreného stacku
    /// !35 (V3) → !38 (V4) → !37 (V5): zlúčiť ho v inom poradí znamená
    /// aplikovať V5 bez V4. `apply_module_migrations` to istí aj za behu
    /// (`Gap` / `AboveBinary` / `UnappliedBelowHead`), ale táto brána chybu
    /// ukáže v CI — teda skôr, než ju niekto musí riešiť na bežiacej inštalácii.
    #[test]
    fn d62_finance_ladder_matches_schema_version() {
        let versions: Vec<i64> = FINANCE.migrations().iter().map(|m| m.version).collect();
        let expected: Vec<i64> = (1..=FIN_SCHEMA_VERSION).collect();
        assert_eq!(
            versions, expected,
            "čísla migrácií musia byť presne 1..=FIN_SCHEMA_VERSION ({FIN_SCHEMA_VERSION}); \
             poradie verzií sa musí rovnať poradiu merge"
        );
        assert_eq!(
            FINANCE.version(),
            FIN_SCHEMA_VERSION,
            "version() modulu sa musí rovnať FIN_SCHEMA_VERSION, inak sa migrácia \
             nad verziou binarky ticho preskoci"
        );
    }

    fn op_json(op_id: &str, t: &str, book: &str, extra: Value) -> String {
        let mut m = Map::new();
        m.insert("op_id".into(), json!(op_id));
        m.insert("type".into(), json!(t));
        m.insert("book_id".into(), json!(book));
        m.insert("ts".into(), json!(1_700_000_000i64));
        m.insert("by".into(), json!("aa".repeat(32)));
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        serde_json::to_string(&Value::Object(m)).unwrap()
    }

    const UUID_A: &str = "550e8400-e29b-41d4-a716-446655440000";
    const UUID_B: &str = "6ba7b810-9dad-11d1-80b4-00c04fd430c8";

    #[test]
    fn f18a_parse_op_accepts_and_rejects() {
        let ok = parse_op(&op_json(UUID_A, "book_create", UUID_B, json!({}))).unwrap();
        assert_eq!(ok.op_type, "book_create");
        // zly tvar op_id
        assert!(parse_op(&op_json("nope", "book_create", UUID_B, json!({}))).is_err());
        // neznamy typ (transakcie tento rez polovicne nerealizuje)
        assert!(parse_op(&op_json(UUID_A, "txn_create", UUID_B, json!({}))).is_err());
        // amount musi byt retazec, nie cislo (D-35: nikdy REAL)
        assert!(parse_op(&op_json(
            UUID_A,
            "book_create",
            UUID_B,
            json!({"data": {"amount": 10.5}})
        ))
        .is_err());
        // kanonicky desatiny text s 9 miestami = zamietnutie uz na vstupe
        assert!(parse_op(&op_json(
            UUID_A,
            "book_create",
            UUID_B,
            json!({"data": {"amount": "1.123456789"}})
        ))
        .is_err());
    }

    #[test]
    fn f18a_currency_scales() {
        assert_eq!(resolve_currency_scale("EUR", None).unwrap(), 2);
        assert_eq!(resolve_currency_scale("JPY", None).unwrap(), 0);
        assert_eq!(resolve_currency_scale("XAU", Some(4)).unwrap(), 4);
        // **WI 275 (D-159):** pred WI 275 tento assert znel
        // `assert_eq!(resolve_currency_scale("XAU", None).unwrap(), 2)` —
        // teda pinoval presne ten defekt, ktorý karta opravuje: neznámy
        // kód dostal vymyslené číslo. Dnes musí padnúť hlasno, s menom.
        let e = resolve_currency_scale("XAU", None).unwrap_err();
        assert!(
            e.starts_with("currency_scale_unknown:"),
            "neznama mena bez deklarovanej skaly nesmie dostat cislo: {e}"
        );
        assert!(resolve_currency_scale("EUR", Some(3)).is_err());
        assert!(resolve_currency_scale("XAU", Some(9)).is_err());
        assert!(resolve_currency_scale("eu", None).is_err());
        // suma vs. skala (D-35)
        assert!(check_amount_scale("10.34", 2).is_ok());
        assert!(check_amount_scale("10.345", 2).is_err());
        assert!(check_amount_scale("10", 2).is_ok());
        assert!(check_amount_scale("-10.30", 2).is_ok());
        // kanonický tvar (vedľajšie nuly, exponent) rieši `parse_op` —
        // `check_amount_scale` je škála + rozsah i64, volá sa až po parse
        assert!(check_amount_scale("010.30", 2).is_ok());
        assert!(parse_op(&op_json(UUID_A, "book_create", UUID_B, json!({"data": {"amount": "010.30"}}))).is_err());
        assert!(parse_op(&op_json(UUID_A, "book_create", UUID_B, json!({"data": {"amount": "1e3"}}))).is_err());
    }

    /// **WI 275 (D-159, D-75): neznámy kód sa nedomýšľa.** Karta menuje
    /// presne tento defekt: `resolve_currency_scale` vrátil pre unknown
    /// code bez deklarácie tichú `2`. Dvojka smie zostať len tam, kde je
    /// faktom o mene — v tabuľke registrovaných ISO kódov.
    ///
    /// Každé pravidlo má vlastný assert, aby mutácia (povoliť default,
    /// zameniť kód chyby, uprieť škálu JPY/BTC) sčervenela test:
    #[test]
    fn wi275_resolver_neznama_mena_bez_deklacie_hlasne_zlyha() {
        // (1) neznámy kód bez deklarácie = menovaný kód, nie číslo
        let e = resolve_currency_scale("XAU", None).unwrap_err();
        assert!(
            e.starts_with("currency_scale_unknown:"),
            "chyba musí byť menovaná (D-64), nie vymyslené číslo: {e}"
        );
        // BTC nie je v tabuľke `iso_currency_scale` — bez deklarácie
        // nesmie dostať 2, hoci `fin_currency` ho má so škálou 8: resolver
        // bez DB nesmie tvrdiť to, čo nevie.
        let e = resolve_currency_scale("BTC", None).unwrap_err();
        assert!(
            e.starts_with("currency_scale_unknown:"),
            "BTC bez deklarácie nesmie dostať tichú 2: {e}"
        );
        // (2) registrovaná mena so škálou 0 (celočíselná) si drží 0
        assert_eq!(resolve_currency_scale("JPY", None).unwrap(), 0, "JPY = skala 0, nie 2");
        assert_eq!(resolve_currency_scale("JPY", Some(0)).unwrap(), 0, "deklarácia 0 je fakt");
        // (3) skala 8 je legal per CHECK (fin_currency.scale BETWEEN 0 AND 8)
        assert_eq!(resolve_currency_scale("BTC", Some(8)).unwrap(), 8, "BTC deklaroval 8 = 8");
        assert_eq!(resolve_currency_scale("XTS", Some(0)).unwrap(), 0, "vlastná mena so škálou 0");
        assert_eq!(resolve_currency_scale("XAU", Some(4)).unwrap(), 4, "deklarácia vlastnej meny");
        // (4) registrované ISO so škálou 2 si držia 2 — byte-identicky
        assert_eq!(resolve_currency_scale("EUR", None).unwrap(), 2, "EUR = fakt, nie default");
        assert_eq!(resolve_currency_scale("USD", None).unwrap(), 2, "USD = fakt, nie default");
        // (5) konflikt deklarácie s ISO faktom ostáva zachovaný
        assert!(resolve_currency_scale("EUR", Some(3)).is_err(), "EUR nemôže mať škálu 3");
        assert!(resolve_currency_scale("XAU", Some(9)).is_err(), "skala 9 je mimo CHECK rozsah");
    }

    /// **WI 275 — historická akceptácia (pravidlo #1788, poučenie WI 149).**
    /// Operácia s neznámou menou bez `currency_scale` bola pred WI 275
    /// živou cestou **prijatá aj aplikovaná** so škálou 2 — leží v logoch
    /// na uzloch používateľov. Replay ju musí prijať a aplikovať
    /// **byte-identicky** (rovnaká projekcia, rovnaký checksum); živá
    /// cesta ju dnes odmieta. Test meria obe strany:
    ///
    /// - poistka: fixtura je skutočne tým tvarom, ktorý živá cesta odmieta
    ///   (`parse_op` → `currency_scale_unknown:`), inak test nedokazuje to,
    ///   čo tvrdí;
    /// - (A) aplikácia logu (Replay parse + `apply_op`) uloží účet so
    ///   škálou 2 a sumou 1000 minor — presne ako pred WI 275;
    /// - (B) `rebuild_projection` z toho istého logu dá **ten istý
    ///   checksum** — rebuild sa nesmie rozísť s aplikáciou.
    #[test]
    fn wi275_rebuild_prija_hist_ucet_bez_deklarovanej_skaly() {
        let book = UUID_B;
        let acc = "a1b2c3d4-0000-4000-8000-a00000000021";
        let by = "aa".repeat(32);
        let op = |i: u8, t: &str, extra: Value| -> String {
            let mut m = Map::new();
            m.insert(
                "op_id".into(),
                json!(format!("f2750000-0000-4000-8000-0000000000{i:02x}")),
            );
            m.insert("type".into(), json!(t));
            m.insert("book_id".into(), json!(book));
            m.insert("ts".into(), json!(1_700_000_000i64 + i as i64));
            m.insert("by".into(), json!(by));
            if let Value::Object(e) = extra {
                for (k, v) in e {
                    m.insert(k, v);
                }
            }
            Value::Object(m).to_string()
        };
        let ops = vec![
            op(
                1,
                "book_create",
                json!({"data": {
                    "name": "Pred-wi275 kniha",
                    "template": "empty",
                    "settings": Settings::defaults().json(),
                }}),
            ),
            // **historická op:** neznáma mena, žiadny `currency_scale`,
            // suma v tvare, ktorý zodpovedal tichej dvojké
            op(
                2,
                "account_create",
                json!({"data": {
                    "account_id": acc,
                    "name": "Zlato",
                    "type": "checking",
                    "currency": "XAU",
                    "initial_balance": "10.00",
                }}),
            ),
        ];

        // poistka: živá cesta dnes túto op odmieta menovaným kódom
        let zivy_err = parse_op(ops.last().unwrap()).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("currency_scale_unknown:"),
            "fixtura musí byť tvar, ktorý živá cesta odmieta, inak test \
             nedokazuje historickú akceptáciu: {}",
            zivy_err.reason
        );

        // (A) aplikácia logu: append + Replay parse + `apply_op` (vzor
        //     `wi162_rebuild_prija_hist_op_s_konfliktom_expected_version`)
        let mut zivy = Store::open_in_memory().unwrap();
        zivy
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        zivy
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for o in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: o.clone() },
                    )?;
                    let parsed = parse_op_in(o, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();
        let (scale, init): (i64, i64) = zivy
            .read_conn()
            .query_row(
                "SELECT currency_scale, initial_balance FROM fin_account \
                 WHERE book_id = ?1 AND account_id = ?2",
                params![book, acc],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(scale, 2, "historická op sa aplikuje so škálou 2 presne ako pred WI 275");
        assert_eq!(init, 1_000, "10.00 pri škále 2 = 1000 minor (projekcia sa nesmie zmeniť)");
        let sucet_ziva = book_checksum(zivy.read_conn(), book).unwrap();

        // (B) ten istý log, projekcia stavaná REBUILDOM od nuly
        let mut replay = Store::open_in_memory().unwrap();
        replay
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        replay
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for o in &ops {
                    Store::append_node_record_in(tx, &ch.id, &Payload::FinOp { op: o.clone() })?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_rebuild = rebuild_projection(&mut replay, book)
            .expect("rebuild MUSÍ prijať historickú op s neznámou menou bez deklarovanej škály");
        assert_eq!(
            sucet_rebuild, sucet_ziva,
            "rebuild logu musí dať tú istú projekciu ako aplikácia živého vstupu"
        );
    }

    /// **D-75:** kanonický peňažný vstup. Každé pravidlo má vlastný assert so
    /// svojím vysvetlením, aby mutácia pravidla (povoliť viac miest, povoliť
    /// menej, prijať celé číslo bez bodky) **sčervenela test**, nie len diff.
    #[test]
    fn d75_amount_canonical_requires_exactly_scale_decimals() {
        // platné tvary (EUR, scale 2)
        assert!(check_amount_canonical("10.00", 2).is_ok(), "presne 2 miesta je platné");
        assert!(check_amount_canonical("-2.50", 2).is_ok(), "záporná suma je platná");
        assert!(check_amount_canonical("1000.00", 2).is_ok(), "veľká suma s 2 miestami je platná");
        assert!(
            check_amount_canonical("010.00", 2).is_err(),
            "začiatočná nula nie je kanonický tvar — rovnako ju odmieta `is_canonical_decimal`"
        );
        assert!(
            check_amount_canonical("0.05", 2).is_ok(),
            "sama nula pred bodkou je kanonická, viacnásobná nie"
        );
        assert!(
            check_amount_canonical("000", 0).is_err(),
            "škála 0: \"000\" nie je kanonické celé číslo"
        );

        // menej desatinných miest — presne tá chyba z FE !41 (`"1000"` za 10,00 €)
        assert!(check_amount_canonical("1000", 2).is_err(), "\"1000\" bez bodky musí byť 400");
        assert!(check_amount_canonical("10", 2).is_err(), "\"10\" bez bodky musí byť 400");
        assert!(check_amount_canonical("10.5", 2).is_err(), "1 miesto pri škále 2 musí byť 400");
        assert!(check_amount_canonical("12.", 2).is_err(), "bodka bez číslic musí byť 400");

        // viac desatinných miest
        assert!(check_amount_canonical("10.005", 2).is_err(), "3 miesta pri škále 2 musia byť 400");
        assert!(check_amount_canonical("10.345", 2).is_err(), "3 miesta pri škále 2 musia byť 400");

        // tvar
        assert!(check_amount_canonical(".50", 2).is_err(), "chýbajúca celá časť musí byť 400");
        assert!(check_amount_canonical("+10.00", 2).is_err(), "plus nie je kanonický tvar");
        assert!(check_amount_canonical("1,00", 2).is_err(), "čiarka nie je desatinná čiarka");
        assert!(check_amount_canonical("1.2.3", 2).is_err(), "dve bodky musia byť 400");
        assert!(check_amount_canonical("", 2).is_err(), "prázdny reťazec musí byť 400");
        assert!(check_amount_canonical("1e3", 2).is_err(), "exponent musí byť 400");

        // škála 0 (JPY): desatinná časť sa nepripúšťa vôbec, minor = major
        assert!(check_amount_canonical("1000", 0).is_ok(), "JPY: celé číslo je kanonické");
        assert!(check_amount_canonical("1000.0", 0).is_err(), "JPY: akákoľvek desatinná časť musí byť 400");
        assert!(check_amount_canonical("10.5", 0).is_err(), "JPY: zlomok najmenšej jednotky neexistuje");

        // škála 3 (BHD): tri miesta, nie dve
        assert!(check_amount_canonical("1.000", 3).is_ok(), "BHD: presne 3 miesta je platné");
        assert!(check_amount_canonical("1.00", 3).is_err(), "BHD: 2 miesta nestačia");

        // správa nesie kód pred dvojbodkou a očakávaný počet miest (D-75 bod 2)
        let e = check_amount_canonical("1000", 2).unwrap_err();
        assert!(
            e.reason.contains("amount_format:"),
            "dôvod musí začínať kódom amount_format, dostalo sa: {}",
            e.reason
        );
        assert!(
            e.reason.contains("presne 2"),
            "správa musí povedať očakávaný počet miest, dostalo sa: {}",
            e.reason
        );
    }

    /// **WI 433 — strop cifier sídli v `parse_op_in` a platí LEN pre
    /// `ParseMode::Live`.** Test je napísaný tak, aby **zlyhal**, keby sa strop
    /// vrátil do `is_canonical_decimal` (potom by (b) neprešiel v Live ani
    /// (c) v Replay), aj aby zlyhal, keby strop vôbec nebol (potom by (a)
    /// neprešlo). Hranica je odvodená: `Decimal::MAX =
    /// 79228162514264337593543950335` = 29 cifer celej časti.
    #[test]
    fn wi433_strop_cifer_plati_len_live_a_replay_prija_36_cifernu_sumu() {
        let plan = |amount: &str| {
            json!({
                "plan_id": "11111111-1111-4111-8111-111111111111",
                "account_id": "22222222-2222-4222-8222-222222222222",
                "frequency": "monthly",
                "day_of_month": 15,
                "amount": amount,
                "currency": "EUR",
            })
        };
        let op_s_sumou = |amount: &str| {
            op_json(UUID_A, "plan_create", UUID_B, json!({"data": plan(amount)}))
        };

        // (a) **ŽIVÁ CESTA odmietne 30 cifer** celej časti — nad `Decimal::MAX`
        //     sa suma ani neparsuje (`RateParseError::OutOfRange`).
        let cifry30 = "9".repeat(30);
        let suma30 = format!("{cifry30}.00");
        let e = parse_op(&op_s_sumou(&suma30))
            .expect_err("živá cesta musí odmietnuť sumu s 30 ciframi celej časti")
            .reason;
        assert_eq!(
            e,
            format!("fin.op: amount '{suma30}' nie je kanonicky desatiny text"),
            "veta musí zostať **tá istá** ako existujúca tvarová veta — \
             WI 433 nesmie zaviesť nový kód (abecedu kódov drží OTÁZKA 716 u riaditeľa)"        );

        // (b) **Hranica 29 cifer musí Live pustiť** — `Decimal::MAX` je ešte
        //     čitateľný a odmietnuť ho by bola zmena kontraktu pre sumu, ktorú
        //     doména prečíta. Znamienko sčíta cifry celej časti až po `-`.
        let cifry29 = "9".repeat(29);
        assert!(
            parse_op(&op_s_sumou(&format!("{cifry29}.00"))).is_ok(),
            "29 cifer (`Decimal::MAX`) musí živá cesta prijať"
        );
        assert!(
            parse_op(&op_s_sumou(&format!("-{cifry29}.00"))).is_ok(),
            "29 cifer + znamienko musí živá cesta prijať"
        );

        // (c) **`ParseMode::Replay` tú istú sumu stále prijíma.** Toto nie je
        //     diera — je to obnova archívu a rebuild projekcie. Pravidlo WI 162
        //     (#1788): log aj archív musia prijať všetko, čo bolo kedykoľvek
        //     prijaté živou cestou. 36-ciferná suma je presne tá, ktorú
        //     dokumentuje premise testu
        //     `rest_plans::row_s_sumou_mimo_rozsahu_domeny_nema_minor_klice_spolu`
        //     — uzol ju mohol prijať pred WI 433 a čítací pohľad na ňu odpovie
        //     `(Null, Null)` bez minor kľúčov.
        let suma36 = format!("{}.00", "9".repeat(36));
        let op36 = op_s_sumou(&suma36);
        let replay = parse_op_in(&op36, ParseMode::Replay)
            .expect("Replay MUSÍ prijať 36-cifernú sumu z logu/archívu (WI 162)");
        assert_eq!(
            replay.data.get("amount"),
            Some(&json!(suma36)),
            "Replay neprepisuje obsah záznamu: `data` ostávajú bez zmeny"
        );
        // Replay vetva nie je mŕtva: na tom istom vstupe sa rozíde s Live
        assert!(
            parse_op(&op36).is_err(),
            "Live ten istý 36-ciferný záznam odmieta — rozdiel je len v režime"
        );
    }

    /// **WI 433 — tvarová stráž súčtu nesmie niesť strop dĺžky.** Pinuje
    /// premise, ktorú používa `rest_plans::row_s_sumou_mimo_rozsahu_domeny_nema_minor_klice_spolu`:
    /// `is_canonical_decimal` **nemá strop na dĺžku čísla**, doména áno. Ak by
    /// sa strop vrátil do stráže, tento test sčervená skôr, než sa zlomí
    /// rebuild projekcie na produkčnom logu.
    #[test]
    fn wi433_is_canonical_decimal_nema_strop_na_dlzku_sumy() {
        let suma36 = format!("{}.00", "9".repeat(36));
        assert!(
            is_canonical_decimal(&suma36),
            "stráž tvaru MUSÍ pustiť 36 cifer — premise zmeraného merania v `rest_plans`"
        );
        assert_eq!(
            amount_whole_digits(&suma36),
            36,
            "mierka stropu počíta cifry celej časti, nie dĺžku reťazca"
        );
        assert_eq!(amount_whole_digits("-123.45"), 3, "znamienko sa nepočíta");
        assert_eq!(amount_whole_digits("0"), 1, "bez desatinnej časti");
        // 12-ciferná celá časť je pri mierke 2 bežná suma; strop uložiteľnosti
        // (11 cifer pri najhoršej mierke 8) SEM nepatrí.
        assert!(
            is_canonical_decimal("123456789012.00"),
            "12-ciferná celá časť musí zostať platná (mierka 2)"
        );
    }

    /// **D-75 + D-35:** `check_amount_scale` zostáva **tolerantný** voči
    /// menej miestam — volá sa aj pri replayi a rozsahu i64. Ak by sa
    /// kanonické pravidlo dostalo do neho, staré operácie na dev uzle by
    /// neprešli a rebuild by spadol. Tento test je poistka, že sa to nezamieňa.
    #[test]
    fn d75_scale_check_stays_tolerant_for_replay() {
        assert!(
            check_amount_scale("10", 2).is_ok(),
            "check_amount_scale musí prijať \"10\" — replay a i64 rozsah"
        );
        assert!(
            check_amount_canonical("10", 2).is_err(),
            "kanonický validátor naopak \"10\" odmieta"
        );
    }

    #[test]
    fn f18a_uuid_and_hex() {
        assert!(is_uuid(UUID_A));
        assert!(!is_uuid(&UUID_A.to_uppercase()));
        assert!(!is_uuid("550e8400-e29b-41d4-a716-44665544000"));
        assert!(is_hex64(&"aa".repeat(32)));
        assert!(!is_hex64(&"aa".repeat(31)));
        // uuid_v4 je v4 lowercase a vzdy iny
        let a = uuid_v4();
        let b = uuid_v4();
        assert_ne!(a, b);
        assert!(is_uuid(&a));
        assert_eq!(&a[14..15], "4");
    }

    #[test]
    fn f18a_category_ids_are_deterministic() {
        let a = category_uuid(UUID_B, "Jedlo");
        let b = category_uuid(UUID_B, "Jedlo");
        assert_eq!(a, b, "id kategore je derivovane, nie nahodne");
        assert_ne!(a, category_uuid(UUID_B, "Doprava"));
        assert!(is_uuid(&a));
    }

    #[test]
    fn f18a_templates_have_categories() {
        assert!(!template_categories("family", "sk").is_empty());
        assert!(!template_categories("business", "en").is_empty());
        assert!(template_categories("empty", "de").is_empty());
        let cats = categories_json("family", "sk", UUID_B);
        assert!(cats
            .iter()
            .all(|c| c["id"].is_string() && c["kind"] != Value::Null));
    }

    /// **D-35, determinizmus projekcie:** rovnaka operacia aplikovana na
    /// dva prazdne uzly (in-memory store) musi dat identicku projekciu —
    /// checksum bez casu a nahodnosti v projekcii.
    #[test]
    fn f18a_projection_is_deterministic_across_stores() {
        let mut s1 = Store::open_in_memory().unwrap();
        let mut s2 = Store::open_in_memory().unwrap();
        for s in [&mut s1, &mut s2] {
            s.apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
                .unwrap();
        }
        let op = FinOp {
            op_id: UUID_A.into(),
            op_type: "book_create".into(),
            book_id: UUID_B.into(),
            ts: 1_700_000_000,
            by: "aa".repeat(32),
            expected_version: None,
            data: json!({
                "name": "Dom",
                "template": "family",
                "settings": Settings::defaults().json(),
                "categories": categories_json("family", "sk", UUID_B),
            }),
        };
        let hash = RecordHash([7u8; 32]);
        for s in [&mut s1, &mut s2] {
            apply_op(s.module_conn(), &op, &hash).unwrap();
        }
        let c1 = book_checksum(s1.module_conn(), UUID_B).unwrap();
        let c2 = book_checksum(s2.module_conn(), UUID_B).unwrap();
        assert_eq!(c1, c2, "projekcia je cista funkcia logu");
        // idempencia: druha aplikacia tej istej op_id je no-op
        apply_op(s1.module_conn(), &op, &RecordHash([9u8; 32])).unwrap();
        assert_eq!(book_checksum(s1.module_conn(), UUID_B).unwrap(), c1);
        let meta = projection_meta(s1.module_conn(), UUID_B).unwrap().unwrap();
        assert_eq!(meta.0, FIN_PROJECTION_VERSION);
    }

    /// **D-59 (variant A): zápis nesmie počítať kontrolný súčet — meranie O(1).**
    ///
    /// Meriame priamo v aplikácii operácií, nie cez WS, lebo fixná réžia
    /// prepravy (hello, append, ack) signál zakryje: pri 2 000 riadkoch je
    /// prepočet súčtu ~3 ms na operáciu, ale WS koliesko je ~6 ms. Testuje sa
    /// preto pomer **prvej a poslednej dávky 250 operácií** — pri lenivom
    /// súčte je plochý, pri eager by posledná dávka skenovala v priemere
    /// 1 875 riadkov oproti 125, teda ~10×.
    ///
    /// Tvrdenie je asymptotické (D-60), nie milisekundy: číslo vypíšeme s pinom
    /// commitu, runnera a dátuma (G0h).
    #[test]
    fn f18c_zapis_nepocita_sucet_meranie_o1() {
        use std::time::Instant;
        let mut s = Store::open_in_memory().unwrap();
        s.apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        let book = UUID_B;
        let acc = "a1b2c3d4-0000-4000-8000-a00000000001";
        let apply = |s: &mut Store, op_id: &str, t: &str, data: Value| {
            let op = parse_op(&op_json(op_id, t, book, data)).unwrap();
            apply_op(s.module_conn(), &op, &RecordHash([7u8; 32])).unwrap();
        };
        apply(
            &mut s,
            UUID_A,
            "book_create",
            json!({"data": {
                "name": "Meracia kniha",
                "template": "empty",
                "settings": Settings::defaults().json(),
                "categories": [],
            }}),
        );
        apply(
            &mut s,
            "a1b2c3d4-0000-4000-8000-a00000000002",
            "account_create",
            json!({"data": {
                "account_id": acc,
                "name": "Merany ucet",
                "type": "checking",
                "currency": "EUR",
            }}),
        );

        // davka 250 transakcii; `uid_at` drzi tvar UUID v4 (verzia na 14.,
        // varianta na 19. znaku), inak parse_op op_id odmietne
        // hex, nie desatiny format — `{}` by z groupy urobil decimal a tvar
        // UUID by bol preč; counter je len v poslednej groupe, aby dĺžka
        // nevyrostla (i + 100_000 by v `{}` groupe prerástol cez 4 znaky)
        let uid_at = |i: usize| format!("a1b2c3d4-0000-4000-8000-{:012x}", 0xb000_0000_0000 + i);
        let batch_ms = |s: &mut Store, from: usize| -> f64 {
            let t = Instant::now();
            for i in from..from + 250 {
                let op = parse_op(&op_json(
                    &uid_at(i),
                    "txn_create",
                    book,
                    json!({"data": {
                        "tx_id": uid_at(i + 100_000),
                        "account_id": acc,
                        "date": format!("2026-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1),
                        "amount": "1.00",
                    }}),
                ))
                .unwrap();
                apply_op(s.module_conn(), &op, &RecordHash([9u8; 32])).unwrap();
            }
            t.elapsed().as_secs_f64() * 1000.0
        };

        let base = checksum_computes();
        let mut batches = Vec::new();
        let mut done = 0usize;
        while done < 2_000 {
            batches.push(batch_ms(&mut s, done));
            done += 250;
        }
        let after_writes = checksum_computes();
        let first = batches[0];
        let last = batches[batches.len() - 1];
        println!(
            "D-59 MERANIE zapis: davka-250 prvá {first:.1} ms, posledná {last:.1} ms, \
             pomer {:.2}, spolu {:.0} ms pri 2000 transakciach",
            last / first,
            batches.iter().sum::<f64>()
        );
        // **D-92: tvrdé tvrdenie je počítadlo, nie čas.** Pri 2 000 zápisoch
        // nesmie `compute_book_checksum` zavolať ani raz. Časy dávok ostávajú
        // vo výstupe ako informácia (D-60), ale nič netvrdia — na zdieľanom
        // runneri bol pomer 1.99 šum, nie regresia.
        assert_eq!(
            after_writes - base,
            0,
            "zápis nesmie počítať kontrolný súčet (D-59): {base} → {after_writes} \
             cez 2 000 zápisov; časy: prvá dávka {first:.1} ms, posledná {last:.1} ms"
        );
        // súčet sa po 2 000 operáciách ešte nikdy nepočítal — cache je prázdna
        let meta = projection_meta(s.module_conn(), book).unwrap().unwrap();
        assert_eq!(meta.1, "", "po zápise musí byť cache neplatná (D-59)");
        assert_eq!(meta.2, 0, "checksum_version nesmie tvrdiť, že cache platí");
        // a po prvom počítaní už platí
        //
        // Rýchla poistka proti prázdemu testu: keby počítadlo vôbec nerástlo,
        // tvrdenie vyššie by bolo pravdivé zadarmo. Toto drží, že meriame niečo,
        // čo sa skutočne deje.
        let sum = book_checksum(s.module_conn(), book).unwrap();
        assert_eq!(
            checksum_computes() - after_writes,
            1,
            "po výzve `book_checksum` pri neplatnej cache musí padnúť práve jeden výpočet"
        );
        let meta = projection_meta(s.module_conn(), book).unwrap().unwrap();
        assert_eq!(meta.1, sum);
        assert_eq!(meta.2, meta.0, "cache viazaná na projection_version");
    }

    /// **Matica 5 rolí (doc 1018 §4)** — tabuľka je testovaná tak, ako je
    /// napísaná v dokumente: čítanie pre všetky role, správa pre
    /// owner+manager, prevod vlastníctva len pre ownera. Legacy aliasy
    /// sa normalizujú **pred** verdiktom (editor≡member, viewer≡reader —
    /// ani jeden nesmie spravovať).
    #[test]
    fn f18a_role_matrix_matches_doc_1018_section4() {
        for role in ROLES {
            for action in ["book_read", "settings_read", "members_list"] {
                assert!(role_allows(role, action), "{role} smie {action}");
            }
            let manage = matches!(role, "owner" | "manager");
            for action in ["settings_update", "member_add", "member_remove"] {
                assert_eq!(role_allows(role, action), manage, "{role}: {action}");
            }
            // **WI 432 (rozhodnutie #5037):** všetkých sedem investičných
            // opov tvorí v matici **jeden riadok** — owner+manager,
            // accountant/member/reader nie (rovnaký riadok ako `asset_*`,
            // WI 349 #4768). Meriame tu len verdikt `role_allows`, nie
            // bránovú sémantiku `stock_close`/`stock_reopen` (karta 428).
            for action in investments::INVESTMENT_OP_TYPES {
                assert_eq!(role_allows(role, action), manage, "{role}: {action}");
            }
            assert_eq!(
                role_allows(role, "owner_transfer"),
                role == "owner",
                "{role}: owner_transfer"
            );
        }
        // aliasy: editor→member, viewer→reader (nesmia spravovať)
        assert!(!role_allows("editor", "settings_update"));
        assert!(!role_allows("viewer", "member_remove"));
        assert!(role_allows("editor", "settings_read"));
        // aliasy nesmia ani zapisovať investície (#5037)
        assert!(!role_allows("editor", "trade_buy"));
        assert!(!role_allows("viewer", "price_set"));
        // nečlen/nezná rola: matica nerozhoduje (bráňa `not_member`)
        assert!(!role_allows("niekto", "settings_read"));
    }

    /// **F18p (MYHSN-91):** matica zálohy/obnovy — `backup`,
    /// `backup_download` a **`restore`** (B1/M2, pozn. 1028: obnova číta
    /// archív zdrojovej knihy) smie owner + manager; accountant/member/
    /// reader (aj legacy aliasy) nie. Alias `editor` ≡ `member`, `viewer` ≡
    /// `reader` — ani jeden nesmie zálohovať, sťahovať ani obnovovať.
    #[test]
    fn f18p_backup_role_matrix() {
        for role in ROLES {
            let manage = matches!(role, "owner" | "manager");
            for action in ["backup", "backup_download", "restore"] {
                assert_eq!(role_allows(role, action), manage, "{role}: {action}");
            }
        }
        assert!(!role_allows("editor", "backup"));
        assert!(!role_allows("viewer", "backup_download"));
        assert!(!role_allows("member", "restore"));
        assert!(!role_allows("niekto", "backup"));
    }

    /// Zlúčenie 3→5: kódy aj aliasy, `owner` nie je priraditeľný cez
    /// `member_add` (mení sa len `owner_transfer`).
    #[test]
    fn f18a_role_codes_and_legacy_aliases() {
        assert_eq!(canonical_role("editor"), "member");
        assert_eq!(canonical_role("viewer"), "reader");
        for r in ROLES {
            assert_eq!(canonical_role(r), r, "kanonicke kody su identicke");
        }
        for r in [
            "manager",
            "accountant",
            "member",
            "reader",
            "editor",
            "viewer",
        ] {
            assert!(is_assignable_role(r), "{r} je priraditelna");
        }
        assert!(!is_assignable_role("owner"));
        assert!(!is_assignable_role("admin"));
    }

    /// **Projekcia `owner_transfer`:** cieľ povýši na ownera, bývalý owner
    /// klesne na managera (nie je odomocnený). Zároveň overí, že
    /// `member_add` s legacy rolou (`editor`) uloží kanonický kód —
    /// rebuild starého logu sa rovná migrovanému stavu (v2).
    #[test]
    fn f18a_owner_transfer_projection_and_role_normalization() {
        let mut s = Store::open_in_memory().unwrap();
        s.apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        let owner_hex = "aa".repeat(32);
        let target_hex = "bb".repeat(32);
        let create = FinOp {
            op_id: UUID_A.into(),
            op_type: "book_create".into(),
            book_id: UUID_B.into(),
            ts: 1_700_000_000,
            by: owner_hex.clone(),
            expected_version: None,
            data: json!({"name": "Dom", "template": "empty", "settings": Settings::defaults().json()}),
        };
        apply_op(s.module_conn(), &create, &RecordHash([1u8; 32])).unwrap();
        let add = FinOp {
            op_id: uuid_v4(),
            op_type: "member_add".into(),
            book_id: UUID_B.into(),
            ts: 1_700_000_001,
            by: owner_hex.clone(),
            expected_version: None,
            data: json!({"member_hex": target_hex.clone(), "role": "editor"}),
        };
        apply_op(s.module_conn(), &add, &RecordHash([2u8; 32])).unwrap();
        {
            let conn = s.module_conn();
            assert_eq!(
                member_role(conn, UUID_B, &target_hex).unwrap().unwrap(),
                "member",
                "legacy editor sa ulozi kanonicky (projekcia v2)"
            );
        }
        let transfer = FinOp {
            op_id: uuid_v4(),
            op_type: "owner_transfer".into(),
            book_id: UUID_B.into(),
            ts: 1_700_000_002,
            by: owner_hex.clone(),
            expected_version: None,
            data: json!({"member_hex": target_hex.clone()}),
        };
        apply_op(s.module_conn(), &transfer, &RecordHash([3u8; 32])).unwrap();
        let conn = s.module_conn();
        assert_eq!(
            member_role(conn, UUID_B, &owner_hex).unwrap().unwrap(),
            "manager",
            "bývalý owner zostáva manager"
        );
        assert_eq!(
            member_role(conn, UUID_B, &target_hex).unwrap().unwrap(),
            "owner",
            "ciel je novy owner"
        );
    }

    // --- WI 162 (rozhodnutie riaditeľa #1788): replay nesmie sprísniť -----

    /// **Rebuild musí prijať to, čo živá cesta odmieta** (test 1 z
    /// rozhodnutia #1788).
    ///
    /// Log obsahuje historickú operáciu s konfliktom `expected_version`
    /// (obálka 1, `data` 2). Dve polovice dôkazu:
    /// 1. `rebuild_projection` **prejde** — keby niekto vymazal Replay vetvu
    ///    v `parse_op_in`, tento test sčervenie (overlené mutáciou).
    /// 2. kontrolný súčet obnovenej projekcie sa **rovná** súčtu projekcie,
    ///    ktorú postavila aplikácia tej istej sekvencie — replay teda nie je
    ///    len „nepadlo to“, ale „výsledok je ten istý“.
    #[test]
    fn wi162_rebuild_prija_hist_op_s_konfliktom_expected_version() {
        let book = UUID_B;
        let by = "aa".repeat(32);
        let ops = hist_ops_with_expected_version_conflict(book, &by);
        // poistka: fixtura je skutočne tým tvarom, ktorý živá cesta odmieta
        let zivy_err = parse_op(ops.last().unwrap()).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("expected_version_conflict:"),
            "fixtura musí byť konflikt, inak test nedokazuje to, čo tvrdí: {}",
            zivy_err.reason
        );

        // (A) aplikácia logu: append + `apply_op` v jednej transakcii (vzor
        //     `create_book`). Projekciu stavia z operácie tak, ako ju uzol
        //     prijal — teda z Replay parsingu, lebo presne takto sa verzia
        //     čítala pred !78 (obálka vyhráva).
        let mut zivy = Store::open_in_memory().unwrap();
        zivy
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        zivy
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = parse_op_in(op, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_ziva = book_checksum(zivy.read_conn(), book).unwrap();
        let (amount, version): (i64, i64) = zivy
            .read_conn()
            .query_row(
                "SELECT amount, version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                params![book, HIST_OPS_TX_ID],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            amount, 1100,
            "historická op musí byť v projekcii (11.00 EUR = 1100 minor)"
        );
        assert_eq!(version, 2, "txn_create → verzia 1, txn_update → verzia 2");

        // (B) ten istý log, projekcia sa stavia REBUILDOM od nuly
        let mut replay = Store::open_in_memory().unwrap();
        replay
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        replay
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    Store::append_node_record_in(tx, &ch.id, &Payload::FinOp { op: op.clone() })?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_rebuild = rebuild_projection(&mut replay, book)
            .expect("rebuild MUSÍ prijať historickú op s konfliktom expected_version");
        assert_eq!(
            sucet_rebuild, sucet_ziva,
            "rebuild logu musí dať tú istú projekciu ako aplikácia živého vstupu"
        );
    }

    /// **Živá a Replay vetva sa rozídu presne na jednom mieste** (test 3 a 4
    /// z rozhodnutia #1788). Tá istá veta: `parse_op` (Live) → chyba s
    /// hlavičkou `expected_version_conflict:`, `parse_op_in(…, Replay)` →
    /// `Ok` a efektívna verzia je hodnota **z obálky** (pôvodné správanie:
    /// obálka vyhráva, `data` sa ignorujú).
    ///
    /// Asserty na konci držia opak, ktorý by bol tichou chybou: Replay **nie
    /// je** režim „všetko prejde“. Pravidlá tvaru platia v oboch režimoch
    /// rovnako — inak by rebuild prijímal bajty, ktoré nikdy neboli
    /// operáciou.
    #[test]
    fn wi162_parse_op_live_a_replay_sa_lisia_len_na_expected_version() {
        let conflict = op_json(
            UUID_A,
            "txn_update",
            UUID_B,
            json!({
                "expected_version": 1,
                "data": {"tx_id": UUID_A, "amount": "11.00", "expected_version": 2},
            }),
        );
        let zivy = parse_op(&conflict).unwrap_err();
        assert!(
            zivy.reason.starts_with("expected_version_conflict:"),
            "živá cesta musí konflikt menovať: {}",
            zivy.reason
        );
        let replay = parse_op_in(&conflict, ParseMode::Replay)
            .expect("Replay musí historickú op s konfliktom prijať");
        assert_eq!(
            replay.expected_version,
            Some(1),
            "Replay berie verziu z obálky — pôvodné správanie pred !78"
        );
        assert_eq!(
            replay.data.get("expected_version"),
            Some(&json!(2)),
            "Replay neprepisuje obsah záznamu: `data` ostávajú bez zmeny"
        );
        // Replay vetva nie je mŕtva: na tom istom vstupe sa rozíde s Live
        assert!(parse_op(&conflict).is_err(), "Live ten istý vstup odmieta");
        assert!(
            parse_op_in(&conflict, ParseMode::Replay).is_ok(),
            "Replay ten istý vstup prijíma"
        );
        // bez konfliktu sa oba režimy správajú identicky
        let ok = op_json(
            UUID_A,
            "txn_update",
            UUID_B,
            json!({"expected_version": 1, "data": {"tx_id": UUID_A}}),
        );
        assert_eq!(
            parse_op(&ok).unwrap().expected_version,
            parse_op_in(&ok, ParseMode::Replay).unwrap().expected_version,
            "bez konfliktu je výsledok oboch režimov rovnaký"
        );
        // Replay neobmedzuje pravidlá tvaru: neplatný JSON ani zlý `op_id`
        // neprejdú ani v Replay režime
        assert!(parse_op_in("{", ParseMode::Replay).is_err());
        assert!(
            parse_op_in(
                &op_json("nope", "book_create", UUID_B, json!({})),
                ParseMode::Replay
            )
            .is_err()
        );
    }

    // --- WI 170 (rozhodnutie riaditeľa #1788): neznámy kľúč v histórii -----

    /// **Rebuild musí prijať operáciu s neznámym kľúčom** (test 1 z #1788
    /// aplikovaný na druhú sprísnenú validáciu, z !75 / WI 149).
    ///
    /// Dve polovice dôkazu, obe povinné:
    /// 1. `rebuild_projection` **prejde** — keby `reject_unknown_keys` bežalo
    ///    aj v `ParseMode::Replay`, rebuild zomrie na vlastnom logu (overlené
    ///    mutáciou).
    /// 2. kontrolný súčet obnovenej projekcie sa **rovná** súčtu projekcie,
    ///    ktorú postavila aplikácia tej istej sekvencie — replay teda nie je
    ///    len „nepadlo to“, ale „výsledok je ten istý“.
    #[test]
    fn wi170_rebuild_prija_hist_op_s_neznamym_klucom() {
        let book = UUID_B;
        let by = "bb".repeat(32);
        let ops = hist_ops_with_unknown_key(book, &by);
        // poistka: fixtura je skutočne tým tvarom, ktorý živá cesta odmieta —
        // inak test nedokazuje to, čo tvrdí
        let zivy_err = parse_op(&ops[HIST_UNKNOWN_KEY_OP_INDEX]).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("unknown_field:"),
            "fixtura musí byť neznámy kľúč, inak test meria niečo iné: {}",
            zivy_err.reason
        );

        // (A) aplikácia logu: append + `apply_op` v jednej transakcii, parse
        //     v Replay režime (presne tak, ako to robí rebuild)
        let mut zivy = Store::open_in_memory().unwrap();
        zivy
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        zivy
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = parse_op_in(op, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_ziva = book_checksum(zivy.read_conn(), book).unwrap();
        let amount: i64 = zivy
            .read_conn()
            .query_row(
                "SELECT amount FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                params![book, HIST_UNKNOWN_KEY_TX_ID],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            amount, 1200,
            "položka s neznámym kľúčom sa musí aplikovať normálne (12.00 EUR = 1200 minor)"
        );

        // (B) ten istý log, projekcia sa stavia REBUILDOM od nuly
        let mut replay = Store::open_in_memory().unwrap();
        replay
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        replay
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    Store::append_node_record_in(tx, &ch.id, &Payload::FinOp { op: op.clone() })?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_rebuild = rebuild_projection(&mut replay, book)
            .expect("rebuild MUSÍ prijať historickú op s neznámym kľúčom");
        assert_eq!(
            sucet_rebuild, sucet_ziva,
            "rebuild logu musí dať tú istú projekciu ako aplikácia živého vstupu"
        );
    }

    /// **WI 61 rez 2 (MYHSN-85 / F18j):** historická **rozpočtová** operácia
    /// prejde rebuildom so zhodným kontrolným súčtom a tá istá operácia
    /// **naživo padne s konkrétnym kódom** (`unknown_field`).
    ///
    /// Prečo to hryzie: rozpočtové typy sú nové a ich validácia sa bude
    /// sprísňovať (rez 3: routy, FE). Kto zabudne na `ParseMode`, spätne
    /// zníži logy uzlov, v ktorých rozpočtové operácie ležia — rebuild by
    /// vtedy zlyhal na vlastnom logu. Test drží obe strany: Replay prijme a
    /// súčet je zhodný; Live odmietne s kódom, nie ticho.
    #[test]
    fn wi61_rebuild_prija_hist_rozpocet_a_zivo_padne_s_kodom() {
        let book = UUID_B;
        let by = "bb".repeat(32);
        let ops = hist_ops_budget_unknown_key(book, &by);
        // poistka: fixtura je skutočne tým tvarom, ktorý živá cesta odmieta
        let zivy_err = parse_op(&ops[HIST_BUDGET_OP_INDEX]).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("unknown_field:"),
            "fixtura musí byť neznámy kľúč, inak test meria niečo iné: {}",
            zivy_err.reason
        );
        // Replay ten istý text prijme — a to je presne režim rebuildu
        parse_op_in(&ops[HIST_BUDGET_OP_INDEX], ParseMode::Replay)
            .expect("Replay MUSÍ prijať historickú rozpočtovú op");

        // (A) aplikácia logu: append + `apply_op` v jednej transakcii,
        //     parse v Replay režime (presne tak, ako to robí rebuild)
        let mut zivy = Store::open_in_memory().unwrap();
        zivy
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        zivy
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = parse_op_in(op, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_ziva = book_checksum(zivy.read_conn(), book).unwrap();
        // rozpočet sa **nematerializuje** (žiadna nová tabuľka = žiadne
        // V15, D-100): jediné stopy aplikácie sú markery `fin_applied_op`
        let markery: i64 = zivy
            .read_conn()
            .query_row(
                "SELECT COUNT(*) FROM fin_applied_op WHERE op_id LIKE 'f610b000%'",
                params![],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(markery, 3, "všetky tri operácie musia mať marker aplikácie");

        // (B) ten istý log, projekcia sa stavia REBUILDOM od nuly
        let mut replay = Store::open_in_memory().unwrap();
        replay
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        replay
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    Store::append_node_record_in(tx, &ch.id, &Payload::FinOp { op: op.clone() })?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_rebuild = rebuild_projection(&mut replay, book)
            .expect("rebuild MUSÍ prijať historickú rozpočtovú op s neznámym kľúčom");
        assert_eq!(
            sucet_rebuild, sucet_ziva,
            "rebuild logu s rozpočtovými op musí dať tú istú projekciu ako živá aplikácia"
        );
    }

    /// **Neúspešný rebuild nesmie zničiť funkčnú projekciu** (WI 170, DoD
    /// bod 4 — nadväzuje na review M3 na `!81`).
    ///
    /// **Čo tento test dokazuje a čo NIE, píšeme to otvorene:**
    /// hlasné zlyhanie robil aj starý kód, lebo apply loop mal tvrdé `?`.
    /// Test teda **nie je dôkaz opravy chyby** — prešiel by aj pred týmto
    /// commitom. Jeho hodnota je dvojitá a merateľná:
    /// 1. **po zlyhaní musí ostať projekcia, ktorá fungovala predtým** —
    ///    `DELETE` na začiatku rebuildu nesmú prežiť chybu, ktorá nastane
    ///    neskôr v tej istej transakcii;
    /// 2. **zámok proti budúcemu rozdielu** — log sa parsuje raz, takže
    ///    tolerancia v jednej slučke sa už nemôže objaviť vedľa netolerancie
    ///    v druhej (presne tá divergencia, ktorú M3 na `!81` našiel).
    #[test]
    fn wi170_rebuild_zlyha_hlasne_a_nenici_funkcnu_projekciu() {
        let book = UUID_B;
        let by = "bb".repeat(32);
        let acc = "b1c2d3e4-0000-4000-8000-b00000000001";
        let tx = "b1c2d3e4-0000-4000-8000-b00000000002";
        let op = |i: u8, t: &str, extra: Value| -> String {
            let mut m = Map::new();
            m.insert(
                "op_id".into(),
                json!(format!("f1700000-0000-4000-8000-0000000000{i:02x}")),
            );
            m.insert("type".into(), json!(t));
            m.insert("book_id".into(), json!(book));
            m.insert("ts".into(), json!(1_700_001_000i64 + i as i64));
            m.insert("by".into(), json!(by));
            if let Value::Object(e) = extra {
                for (k, v) in e {
                    m.insert(k, v);
                }
            }
            Value::Object(m).to_string()
        };
        let good = vec![
            op(
                1,
                "book_create",
                json!({"data": {
                    "name": "Kniha pred poškodením 170",
                    "template": "empty",
                    "settings": Settings::defaults().json(),
                }}),
            ),
            op(
                2,
                "account_create",
                json!({"data": {
                    "account_id": acc,
                    "name": "Beh",
                    "type": "checking",
                    "currency": "EUR",
                }}),
            ),
        ];
        // **Poškodená veta:** suma ako JSON číslo, nie kanonický text (D-68).
        // Zámerne NIE neznámy kľúč — ten je v Replay režime platný (rozhodnutie
        // #1788), a taká fixtúra by preto nemerila poškodenie logu.
        let broken = op(
            3,
            "txn_create",
            json!({"data": {
                "tx_id": tx,
                "account_id": acc,
                "date": "2026-02-06",
                "amount": 10.00,
            }}),
        );

        // Poistka: veta zlyhá v OBOCH režimoch a z rovnakého dôvodu. Bez tohto
        // by test mohol ticho meriť len laxnosť Replay režimu.
        let zivy_err = parse_op_in(&broken, ParseMode::Live).unwrap_err();
        let replay_err = parse_op_in(&broken, ParseMode::Replay).unwrap_err();
        assert!(
            !zivy_err.reason.starts_with("unknown_field:"),
            "fixtura musí byť tvarová chyba, nie neznámy kľúč: {}",
            zivy_err.reason
        );
        assert_eq!(
            zivy_err.reason, replay_err.reason,
            "tvarová chyba musí platiť v oboch režimoch rovnako, inak fixtura \
             nie je poškodený log ale rozdiel režimov"
        );

        // (1) log s dvoma platnými op: projekcia sa aplikuje a je funkčná.
        //     Poškodená veta sa do logu dostane až POTOM — tak, ako to stáva
        //     v realite: log bol platný, pokazil ho až neskorší záznam.
        let mut st = Store::open_in_memory().unwrap();
        st.apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        st.transactional(|tx| {
            let ch = Store::create_channel_in(
                tx,
                &format!("{LEDGER_PREFIX}{book}"),
                ChannelKind::Ledger,
                None,
                true,
            )?;
            for o in &good {
                let env = Store::append_node_record_in(
                    tx,
                    &ch.id,
                    &Payload::FinOp {
                        op: o.clone(),
                    },
                )?;
                let parsed = parse_op_in(o, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
                apply_op(tx, &parsed, &env.hash())?;
            }
            Store::append_node_record_in(
                tx,
                &ch.id,
                &Payload::FinOp {
                    op: broken.clone(),
                },
            )?;
            Ok(())
        })
        .unwrap();
        let sucet_pred = book_checksum(st.read_conn(), book)
            .expect("projekcia pred rebuildom musí existovať");

        // (2) rebuild zlyhá HLASNE a nesie dôvod parse — nie tiché preskočenie
        let err = rebuild_projection(&mut st, book)
            .expect_err("rebuild MUSÍ zlyhať, keď log obsahuje neplatnú vetu");
        let StoreError::ModuleFailure(dovod) = &err else {
            panic!("čakali sme ModuleFailure s dôvodom parse, prišlo: {err:?}");
        };
        assert!(
            dovod.contains(&replay_err.reason),
            "rebuild musí niesť dôvod parse, nie všeobecnú chybu: {dovod}"
        );

        // (3) zlyhanie NESMIE zničiť to, čo fungovalo: DELETE na začiatku
        //     rebuildu žijú v tej istej transakcii ako aplikácia
        let sucet_po = book_checksum(st.read_conn(), book)
            .expect("projekcia po neúspešnom rebuildu musí ostať");
        assert_eq!(
            sucet_po, sucet_pred,
            "neúspešný rebuild nesmie ponechať knihu bez projekcie — \
             vymazané riadky musia vrátiť rollback"
        );
    }

    /// **Živá a Replay vetva sa rozídu len na neznámom kľúči** (test 3 z
    /// #1788). Tá istá veta: Live → chyba s hlavičkou `unknown_field:`,
    /// Replay → `Ok`.
    ///
    /// Asserty na konci držia opak, ktorý by bol tichou chybou: Replay **nie
    /// je** režim „všetko prejde“. Pravidlá tvaru platia v oboch režimoch
    /// rovnako — inak by rebuild prijímal bajty, ktoré nikdy neboli
    /// operáciou.
    #[test]
    fn wi170_parse_op_live_a_replay_sa_lisia_len_na_neznamom_kluci() {
        let s = op_json(
            UUID_A,
            "txn_create",
            UUID_B,
            json!({"data": {
                "tx_id": UUID_A,
                "account_id": UUID_B,
                "date": "2026-02-05",
                "amount": "10.00",
                "amounte": "10.00",
            }}),
        );
        let zivy = parse_op(&s).unwrap_err();
        assert!(
            zivy.reason.starts_with("unknown_field:"),
            "živá cesta musí neznámy kľúč menovať: {}",
            zivy.reason
        );
        let replay = parse_op_in(&s, ParseMode::Replay)
            .expect("Replay musí historickú op s neznámym kľúčom prijať");
        assert_eq!(
            replay.data.get("amounte"),
            Some(&json!("10.00")),
            "Replay neprepisuje obsah záznamu: neznámy kľúč v `data` ostáva"
        );
        assert_eq!(
            replay.data.get("amount"),
            Some(&json!("10.00")),
            "korektné pole sa spracuje rovnako v oboch režimoch"
        );

        // Replay neobmedzuje pravidlá tvaru — tieto MUSIA zlyhať v oboch
        // režimoch, inak by replay prijímal bajty, ktoré nikdy neboli operáciou
        assert!(parse_op_in("{", ParseMode::Replay).is_err(), "neplatny JSON");
        assert!(
            parse_op_in(&op_json("nope", "book_create", UUID_B, json!({})), ParseMode::Replay)
                .is_err(),
            "zlý op_id"
        );
        assert!(
            parse_op_in(
                &op_json(
                    UUID_A,
                    "txn_create",
                    UUID_B,
                    json!({"data": {"tx_id": UUID_A, "date": "2026-02-05", "amount": "10.00"}})
                ),
                ParseMode::Replay
            )
            .is_err(),
            "chybajúce povinné pole `account_id`"
        );
        assert!(
            parse_op_in(
                &op_json(
                    UUID_A,
                    "txn_create",
                    UUID_B,
                    json!({"data": {
                        "tx_id": UUID_A,
                        "account_id": UUID_B,
                        "date": "2026-02-05",
                        "amount": "010.00",
                    }})
                ),
                ParseMode::Replay
            )
            .is_err(),
            "nekanonicka `amount`"
        );
        // bez neznámeho kľúča sa oba režimy správajú identicky
        let ok = op_json(
            UUID_A,
            "txn_create",
            UUID_B,
            json!({"data": {
                "tx_id": UUID_A,
                "account_id": UUID_B,
                "date": "2026-02-05",
                "amount": "10.00",
            }}),
        );
        assert!(parse_op(&ok).is_ok() && parse_op_in(&ok, ParseMode::Replay).is_ok());
    }

    // --- WI 177: `txn_reconcile` a `ParseMode` (sčítanie !80 + !81) ----------

    /// **Behaviorálny test WI 177 (náprava červeného mainu).** Vetva
    /// `txn_reconcile` (z `!80` / WI 60) volala tvarovú bránu
    /// `reject_unknown_keys` bez parametra `ParseMode`, ktorý jej pridala
    /// `!81` (WI 170) — main bol červený na kompilácii (E0061,
    /// `accounts.rs:1038`). Oprava musí držať obe polovice rozhodnutia
    /// riaditeľa #1788, inak by bola len prepísaním jedného režimu:
    ///
    /// 1. **živá cesta tú istú operáciu odmietne** s hlavičkou
    ///    `unknown_field:` — to je zdroj 422 (mapovanie
    ///    `unknown_field` → `UNPROCESSABLE_ENTITY` drží
    ///    `rest_accounts::REJECT_CODES`, WS cesta končí `REJECT_RECORD`);
    /// 2. **replay ju prijme a rebuild dá kontrolný súčet totožný** s
    ///    projekciou postavenou aplikáciou toho istého logu — replay teda
    ///    nie je len „nepadlo to“, reconcile s neznámym kľúčom sa **aplikuje**
    ///    (status `reconciled`, verzia +1) a súčet sedí.
    ///
    /// Fixtura je log, ktorý mohol vzniknúť na uzle bez stráže WI 149:
    /// `txn_reconcile` s korektnými `tx_ids`/`status` a navyše kľúčom `note`,
    /// ktorý táto operácia nikdy nemala.
    #[test]
    fn wi177_txn_reconcile_zije_422_replay_rebuild_sedi() {
        let book = UUID_B;
        let by = "bb".repeat(32);
        let acc = "b1c2d3e4-0000-4000-8000-c00000000001";
        let tx_id = "b1c2d3e4-0000-4000-8000-c00000000002";
        let mk = |i: u8, t: &str, extra: Value| -> String {
            let mut m = Map::new();
            m.insert(
                "op_id".into(),
                json!(format!("f1770000-0000-4000-8000-0000000000{i:02x}")),
            );
            m.insert("type".into(), json!(t));
            m.insert("book_id".into(), json!(book));
            m.insert("ts".into(), json!(1_700_002_000i64 + i as i64));
            m.insert("by".into(), json!(by));
            if let Value::Object(e) = extra {
                for (k, v) in e {
                    m.insert(k, v);
                }
            }
            Value::Object(m).to_string()
        };
        let ops = vec![
            mk(
                1,
                "book_create",
                json!({"data": {
                    "name": "Kniha 177",
                    "template": "empty",
                    "settings": Settings::defaults().json(),
                }}),
            ),
            mk(
                2,
                "account_create",
                json!({"data": {
                    "account_id": acc,
                    "name": "Beh 177",
                    "type": "checking",
                    "currency": "EUR",
                }}),
            ),
            mk(
                3,
                "txn_create",
                json!({"data": {
                    "tx_id": tx_id,
                    "account_id": acc,
                    "date": "2026-03-01",
                    "amount": "10.00",
                }}),
            ),
            // **op s neznámym kľúčom:** `note` nie je povolený kľúč
            // `txn_reconcile` (dovolené sú len `tx_ids`, `status`)
            mk(
                4,
                "txn_reconcile",
                json!({"data": {
                    "tx_ids": [tx_id],
                    "status": "reconciled",
                    "note": "poznamka z vyberu",
                }}),
            ),
        ];
        const RECONCILE_IDX: usize = 3;

        // (0) poistka: fixtura je skutočne tým tvarom, ktorý živá cesta
        //     odmieta — inak test nedokazuje to, čo tvrdí
        let zivy_err = parse_op(&ops[RECONCILE_IDX]).unwrap_err();
        assert!(
            zivy_err.reason.starts_with("unknown_field:"),
            "živá cesta musí neznámy kľúč `txn_reconcile` menovať: {}",
            zivy_err.reason
        );
        let replay_parsed = parse_op_in(&ops[RECONCILE_IDX], ParseMode::Replay)
            .expect("replay MUSÍ prijať txn_reconcile s neznámym kľúčom z logu");
        assert_eq!(
            replay_parsed.data.get("note"),
            Some(&json!("poznamka z vyberu")),
            "replay neprepisuje obsah záznamu: neznámy kľúč v `data` ostáva"
        );

        // (A) aplikácia logu: append + `apply_op` v Replay režime (presne
        //     ako rebuild) — projekcia, proti ktorej meriam súčet rebuildu
        let mut zivy = Store::open_in_memory().unwrap();
        zivy
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        zivy
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    let env = Store::append_node_record_in(
                        tx,
                        &ch.id,
                        &Payload::FinOp { op: op.clone() },
                    )?;
                    let parsed = parse_op_in(op, ParseMode::Replay).map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed, &env.hash())?;
                }
                Ok(())
            })
            .unwrap();
        // efekt sa MUSÍ aplikovať — inak by zhoda súčtov bola falošne zelená
        let (status, version): (String, i64) = zivy
            .read_conn()
            .query_row(
                "SELECT status, version FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
                params![book, tx_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (status.as_str(), version),
            ("reconciled", 2),
            "txn_reconcile z logu sa musí aplikovať (status + verzia)"
        );
        let sucet_ziva = book_checksum(zivy.read_conn(), book).unwrap();

        // (B) ten istý log, projekcia stavená REBUILDOM od nuly
        let mut replay = Store::open_in_memory().unwrap();
        replay
            .apply_module_migrations(FIN_ID, FIN_SCHEMA_VERSION, &FINANCE.migrations())
            .unwrap();
        replay
            .transactional(|tx| {
                let ch = Store::create_channel_in(
                    tx,
                    &format!("{LEDGER_PREFIX}{book}"),
                    ChannelKind::Ledger,
                    None,
                    true,
                )?;
                for op in &ops {
                    Store::append_node_record_in(tx, &ch.id, &Payload::FinOp { op: op.clone() })?;
                }
                Ok(())
            })
            .unwrap();
        let sucet_rebuild = rebuild_projection(&mut replay, book)
            .expect("rebuild MUSÍ prijať txn_reconcile s neznámym kľúčom");
        assert_eq!(
            sucet_rebuild, sucet_ziva,
            "kontrolný súčet rebuildu sa musí rovnať projekcii postavenej aplikáciou toho istého logu"
        );
    }
}
