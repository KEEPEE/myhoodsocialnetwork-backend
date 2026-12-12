//! **WI 264 (F20.2-1):** doména schvaľovania výdavkov **bez schémy**.
//!
//! Karta WI 264 (D-149, riaditeľ): rez WI 264 pridával **len doménové typy a
//! čisté funkcie pravidiel** — žiadny `Store`, žiadny SQL, žiadna migrácia,
//! žiadny `fin.op`, žiadna REST ruta. Migrácia `fin_expense` /
//! `fin_expense_approval` prišla až po OK M2 (D-100, návrh #3253); doménová
//! časť tohto súboru je z WI 264 (bez zmeny až po WI 403, kde mŕtvy
//! rebrík schvaľovateľov zmazalo rozhodnutie #4820), write-cestu (migráciu,
//! bránu, aplikáciu, feed) pridal až rez WI 267 nižšie (D-153 viaže V19 na
//! F20.2-2; po merge `130!174` je rebrík `1..=19`, projekcia 14).
//!
//! # Status je DERIVOVANÝ, nie uložený
//! Rovnaké rozhodnutie ako M2 pre faktúry vo WI 262 (jej bod 4: „status
//! faktúry NEULOŽÍME ako stĺpec — derivovaný z párovania“). `Expense`
//! neobsahuje pole `status`; stav je výhradne funkcia rozhodnutí — v
//! write-ceste ho počíta [`derive_status_from_counts`] nad ich počtmi
//! (a udalosťou zrušenia). Dôvod: uložený status je
//! druhá kópia tej istej skutočnosti a rozíde sa s rozhodnutiami presne
//! tak, ako sa JSON v stĺpci rozíde so stĺpcami (viac k splits.rs).
//!
//! # Peniaze: i64 minor units s mierkou knihy (D-35)
//! `amount_minor` je i64 v najmenších jednotkách; prah politiky
//! (`expense_approval.required_over`) je v minor units priamo — nikdy
//! `f64`, nikdy tiché `2` (WI 222).
//!
//! # Clean-room (D-104)
//! Kód Money Manager Ex sme nečítali.
//! **F20.2 rez 2 (WI 267):** vydavky — write-cesta (vytvorenie, upravenie/
//! zrusenie, schvalovanie). Karta: M2, pisomne OK #3267.
//!
//! Dve tabulky, dva druhy pravdy:
//! - `fin_expense` — samotny vydavok. Stlpec `status` je **cache**: jeho
//!   zdrojom pravdy je `fin_expense_approval`. Brana ho **vzdy prepocitava**
//!   z rozhodnuti a nikdy mu neveri (karta: „status column is a CACHE“).
//! - `fin_expense_approval` — **append-only** rozhodnutia (bez `version`
//!   stlpca). Jeden schvalovatel = jedno rozhodnutie, FINALNE (PK
//!   `(book_id, expense_id, approver_id)`). Druhe kolo neexistuje.
//!
//! Pravidla brany (hlasne menovite kody, D-64):
//! - `approver_id == requester_id` → `expense_self_approval_forbidden` (403)
//!   — zhodný kód s doménovou konštantou `CODE_SELF_APPROVAL_FORBIDDEN` z
//!   WI 264 (jedno pravidlo, jedno meno). SQLite
//!   to nedokaze (hodnoty dvoch stlpcov v jednom riadku viaze az operacia),
//!   preto to **straze brana**, nie CHECK.
//! - Prah a pocet schvalovatelov su **per kniha** v `fin_setting`
//!   (kluce `expense_approval.required_over` v minor units a
//!   `expense_approval.required_approvers`, vychozi 1 — WI 402,
//!   rozhodnutie #4775). Neplatna hodnota →
//!   `expense_policy_invalid` — tichy vychozi hodnot nastavit nemozeme
//!   (D-64: uzol si nesmie domyslat, co kniha znamenala).
//! - `amount_minor > 0` → inak `expense_amount_positive` (D-35: i64 minor
//!   units, nikdy float).
//! - `category_id`/`payee_id` su referencie **cez branu**
//!   (`category_not_found`/`payee_not_found`), `receipt_ref` je len referencia
//!   na doklad (perzistuje sa, nevaliduje sa).
//! - Mena musi sediet menu knihy (`expense_currency_mismatch`) — vydavok je
//!   peniaz knihy, nie vlastna skala (rovnaka ucta ako `check_amount_data`
//!   pri uctoch).
//! - `expense_update` (aj zrusenie) vyzaduje `expected_version`, nesedí →
//!   `expense_version_conflict`; aplikacia stlpec `version` incrementuje.
//! - Schvaleny vydavok **ma fin_transaction ako samostatnu operaciu v logu**
//!   (WI 303 / D-174): pri dovrseni prahu write-cesta appendne `txn_create`
//!   do kanala knihy a aplikuje ho v **tej istej DB transakcii** ako approve
//!   (`rest_accounts::submit_core`, sonda [`completing_movement_op`]).
//!   `apply_approve` uz pohyb nevytava — len derivuje cache-status a zachova
//!   existujuci pointer. Ziadny priamy INSERT mimo op-logu. `tx_id` je
//!   **deterministicky** (UUIDv5-layout z blake3 nad ID vydavku, vzor
//!   `transfer_link::link_id`), nikdy `now()`; `op_id` pohybu je odvodeny od
//!   `op_id` toho approve, ktory dovrsil prah.
//!
//! # D-153 — cislo migracie (po rebaze na `130!174`)
//!
//! Karta viaze **V19** na tento rez, V18 patri M2ho F20.3 projektom
//! (`130!174`) — tie sú v `main` (merge `e0bd81a`), takže konštanta
//! `MIGRATION_V19` sedí na slote **19** a `FIN_SCHEMA_VERSION` je 19.
//! Rebrík je súvislý `1..=FIN_SCHEMA_VERSION` (stráž
//! `d62_finance_ladder_matches_schema_version`); pred rebaze sedela tá istá
//! konštanta na voľnom slote 18, čo bol dočasný stav popísaný v karte —
//! číslo v mene je sľub o poradí pri merge, nie o slotte v rebríku.
//!
//! # `fin_setting` — odklon od karty (zdokumentovaný)
//!
//! Karta píše „existing `fin_setting` table“, ale na maine **neexistuje**
//! (žiadny `fin_setting` v `crates/`; nastavenia knihy boli doteraz stĺpce
//! `fin_book`). Nemeňat stĺpce `fin_book` (publikovaný formát, D-36 aditivita)
//! — preto táto migrácia zakladá minimalnu kľúč→hodnota tabuľku
//! `fin_setting(book_id, key, value)`. **V tomto reze** do nej ešte žiadna
//! operácia nepísala (write-cesta nastavení bola samostatná karta), a preto
//! vtedy nebola v wipe-liste `rebuild_projection`. To platí len historicky:
//! od WI 278 ju píše operácia `book_setting_set` a WI 372 (rozhodnutie
//! riaditeľa #5799) ju do wipe-listu pridal — každá produkčná hodnota je
//! obnoviteľná z logu. V feede kontrolného súčtu **nie je** ani potom, čo sa
//! mažie: je to konfigurácia knihy, nie jej obsah (D-35/D-59).
use super::fields::req_str;
use super::accounts::{reject_unknown_keys, req_uuid};
use super::{categories, role_allows, FinOp, ModuleOpError, ParseMode, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// Jedna žiadosť o výdavok. **Bez poľa `status`** — status sa odvodzuje z
/// rozhodnutí (v write-ceste funkciou [`derive_status_from_counts`]),
/// uložený stĺpec by bol druhá kópia
/// tej istej skutočnosti (rovnaké rozhodnutie ako M2 pre faktúry, WI 262).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expense {
    /// kto výdavok požaduje; jeho hlas v schvaľovaní **nesmie** existovať
    pub requester: String,
    /// suma v **minor units** pri mierke knihy (D-35), nikdy `f64`
    pub amount_minor: i64,
    /// ISO kód meny (napr. `EUR`)
    pub currency: String,
    /// kategória výdavku (text pre tento rez; väzba na `fin_category` až s
    /// migráciou po OK M2)
    pub category: String,
    /// príjemca (text pre tento rez, rovnaká poznámka ako pri kategórii)
    pub payee: String,
    /// účel žiadosti
    pub purpose: String,
    /// referencia na doklad (číslo účtenky / identifikátor prílohy), voliteľné
    pub receipt_ref: Option<String>,
    /// čas vytvorenia (ISO 8601 text; perzistencia príde s migráciou)
    pub created_at: String,
    /// kto žiadosť vytvoril (zvyčajne `requester`, ale delegovaná žiadosť je
    /// legálna — preto samostatné pole)
    pub created_by: String,
}

/// Rozhodnutie schvaľovateľa: schváliť, alebo zamietnuť. Zrušenie nie je
/// rozhodnutie schvaľovateľa — je to samostatná udalosť [`Cancellation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approved,
    Rejected,
}

/// Jeden hlas schvaľovateľa nad výdavkom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalDecision {
    /// kto hlasuje; `approver == expense.requester` je zakázaný
    /// (`expense_self_approval_forbidden`)
    pub approver: String,
    pub decision: Decision,
    /// pri **zamietnutí povinný** (`expense_rejection_reason_required`);
    /// pri schválení môže byť prázdny
    pub reason: String,
    /// čas rozhodnutia (ISO 8601 text)
    pub decided_at: String,
}

/// Zrušenie žiadosti — udalosť, nie hlas. Aj ono vstupuje do derivácie
/// statusu, aby status zostal výhradne funkciou udalostí.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancellation {
    pub by: String,
    pub at: String,
}

/// Stavy výdavku. `Pending` je jediný nekoncový stav; z
/// `Approved`/`Rejected`/`Cancelled` nevedie žiadny prechod
/// (`expense_status_terminal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpenseStatus {
    Pending,
    Approved,
    Rejected,
    Cancelled,
}

/// Menovité kódchy odmietnutí tohto modulu. Testy pinujú **reťazec kódu**,
/// nie HTTP status (D-64).
pub const CODE_SELF_APPROVAL_FORBIDDEN: &str = "expense_self_approval_forbidden";
pub const CODE_STATUS_TERMINAL: &str = "expense_status_terminal";
pub const CODE_STATUS_TRANSITION_INVALID: &str = "expense_status_transition_invalid";
pub const CODE_REJECTION_REASON_REQUIRED: &str = "expense_rejection_reason_required";
pub const CODE_DUPLICATE_APPROVER: &str = "expense_duplicate_approver";

/// Odmietnutie pravidla domény. `code` je strojovo čitateľný menovitý kód,
/// `message` začína tým istým kódom (vzor `transfer_leg_already_linked`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpenseRuleError {
    pub code: &'static str,
    pub message: String,
}

// WI 403 (rozhodnutie directora #4820): mŕtvy rebrík počtu schvaľovateľov —
// `ApprovalLimits` + pomenované prahy, `required_approvers`, `missing_approvers` —
// bol zmazaný, nie napájaný; produkčné kvórum počíta `required_approvers_for`
// nad `policy_raw` (per-knihná politika v `fin_setting`).

/// Validácia jedného rozhodnutia pred jeho prijatím. `prior` sú rozhodnutia
/// už prijaté k tej istej žiadosti.
///
/// Pravidlá (karta WI 264):
/// 1. `approver == requester` → `expense_self_approval_forbidden`,
/// 2. ten istý approver už hlasoval → `expense_duplicate_approver`,
/// 3. zamietnutie s prázdnym/whitespace `reason` →
///    `expense_rejection_reason_required`.
pub fn validate_decision(
    expense: &Expense,
    prior: &[ApprovalDecision],
    decision: &ApprovalDecision,
) -> Result<(), ExpenseRuleError> {
    if decision.approver == expense.requester {
        return Err(ExpenseRuleError {
            code: CODE_SELF_APPROVAL_FORBIDDEN,
            message: format!(
                "expense_self_approval_forbidden: approver `{}` je requester výdavku — \
                 self-approve je zakázaný (karta WI 264, D-149)",
                decision.approver
            ),
        });
    }
    if prior.iter().any(|p| p.approver == decision.approver) {
        return Err(ExpenseRuleError {
            code: CODE_DUPLICATE_APPROVER,
            message: format!(
                "expense_duplicate_approver: `{}` už k tejto žiadosti hlasoval — \
                 ten istý schvaľovateľ nemôže doplniť chýbajúci hlas",
                decision.approver
            ),
        });
    }
    if decision.decision == Decision::Rejected && decision.reason.trim().is_empty() {
        return Err(ExpenseRuleError {
            code: CODE_REJECTION_REASON_REQUIRED,
            message: format!(
                "expense_rejection_reason_required: zamietnutie od `{}` nesmie mať \
                 prázdny dôvod — bez dôvodu nie je zamietnutie preskúmateľné",
                decision.approver
            ),
        });
    }
    Ok(())
}

/// Prechody stavov: `Pending → Approved | Rejected | Cancelled`; z
/// koncových stavov **žiaden** prechod → `expense_status_terminal`.
pub fn allowed_transition(from: ExpenseStatus, to: ExpenseStatus) -> Result<(), ExpenseRuleError> {
    let legal = matches!(
        (from, to),
        (
            ExpenseStatus::Pending,
            ExpenseStatus::Approved | ExpenseStatus::Rejected | ExpenseStatus::Cancelled
        )
    );
    if legal {
        return Ok(());
    }
    if from != ExpenseStatus::Pending {
        return Err(ExpenseRuleError {
            code: CODE_STATUS_TERMINAL,
            message: format!(
                "expense_status_terminal: stav `{from:?}` je koncový — z neho nevedie \
                 žiadny prechod; obnova žiadosti znamená novú žiadosť, nie prepis histórie"
            ),
        });
    }
    Err(ExpenseRuleError {
        code: CODE_STATUS_TRANSITION_INVALID,
        message: format!("expense_status_transition_invalid: prechod `{from:?} -> {to:?}` nie je v povolenej množine"),
    })
}

// WI 403 (rozhodnutie directora #4820): doménový `derive_status` a jeho
// súkromný pomocník `counted_approvers` boli zmazané spolu s mŕtvym
// rebríkom; jediné odvodenie statusu je `derive_status_from_counts`
// (počty rozhodnutí nad zdrojom pravdy `fin_expense_approval`).

/// Migrácia karty (viac v hlavičke modulu o D-153). Dva DDL bloky sú **verbatim**
/// zo špecifikácie M2 (#3267); `fin_setting` je odklon popísaný v hlavičke.
pub const MIGRATION_V19: &str = "
CREATE TABLE fin_expense (
    book_id       TEXT NOT NULL,
    expense_id    TEXT NOT NULL,
    requester_id  TEXT NOT NULL,
    amount_minor  INTEGER NOT NULL,
    currency      TEXT NOT NULL,
    category_id   TEXT,
    payee_id      TEXT,
    purpose       TEXT NOT NULL,
    receipt_ref   TEXT,
    status        TEXT NOT NULL DEFAULT 'pending'
                  CHECK(status IN ('pending','approved','rejected','cancelled')),
    tx_id         TEXT,
    trashed_on    TEXT,
    created_at    INTEGER NOT NULL,
    created_by    TEXT NOT NULL,
    version       INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (book_id, expense_id)
) STRICT;
CREATE INDEX fin_expense_book_status ON fin_expense(book_id, status, created_at)
    WHERE trashed_on IS NULL;
CREATE INDEX fin_expense_book_requester ON fin_expense(book_id, requester_id, created_at)
    WHERE trashed_on IS NULL;
CREATE TABLE fin_expense_approval (
    book_id     TEXT NOT NULL,
    expense_id  TEXT NOT NULL,
    approver_id TEXT NOT NULL,
    decision    TEXT NOT NULL CHECK(decision IN ('approved','rejected')),
    reason      TEXT NOT NULL,
    decided_at  INTEGER NOT NULL,
    PRIMARY KEY (book_id, expense_id, approver_id)
) STRICT;
-- Odklon od karty: `fin_setting` na maine neexistuje (karta predpokladala, že
-- áno). Minimálna per-knihná kľúč→hodnota konfigurácia; hodnoty sa ukladajú
-- ako TEXT a parsujú sa hlasne (`expense_policy_invalid`), nikdy ticho.
CREATE TABLE fin_setting (
    book_id TEXT NOT NULL,
    key     TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (book_id, key)
) STRICT;
";

/// Tri operácie rezu. Dĺžku `OP_TYPES` v `finance.rs` počítá komentár pri
/// poli; pridaním týchto troch rastie 41 → 44 (po V18 projektoch `130!174`).
pub const EXPENSE_OP_TYPES: [&str; 3] = ["expense_create", "expense_update", "expense_approve"];

pub fn is_expense_op(op_type: &str) -> bool {
    EXPENSE_OP_TYPES.contains(&op_type)
}

/// Vydavky **spravuje** Vlastník/Správca (karta: write routes → 403
/// `not_manager`), preto sú v reťazci `rest_accounts::require_action`
/// manage-op ako slovníky — WS aj REST musia hlásiť ten istý kód (D-37).
pub fn is_manage_expense_op(op_type: &str) -> bool {
    EXPENSE_OP_TYPES.contains(&op_type)
}

// --- kľúče politiky a ich vyriešenie (brána: „decision time“) -------------

pub const KEY_REQUIRED_OVER: &str = "expense_approval.required_over";
pub const KEY_REQUIRED_APPROVERS: &str = "expense_approval.required_approvers";

/// Východiskový počet schvaľovateľov, ak kľúč v `fin_setting` **nie je** —
/// WI 402 (rozhodnutie directora #4775) definuje default **1**. Dôvod nie je
/// zľava z pravidla: predvolené 2 blokuje najbežnejšiu knihu (vlastník +
/// jeden zamestnanec), lebo samoschválenie je zakázaný skutok
/// (`CODE_SELF_APPROVAL_FORBIDDEN`) a druhého schvaľovateľa v nej nie je kto
/// dať — výdavok by sa nikdy neschválil. Prísnejšie pravidlo je voľba firmy,
/// nie východiskový stav; píše sa hlasne cez `book_setting_set` (WI 278).
/// Absencia kľúča je **stále iný stav** ako neplatná hodnota: tá tichý
/// výchozí nikdy nedostane (D-64 — tichý výchozí sa nedá nastaviť neplatnou
/// hodnotou, `parse_policy_value` ju odmietne `expense_policy_invalid`).
pub const DEFAULT_REQUIRED_APPROVERS: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Prah v minor units: vydavok **nad** prahom potrebuje
    /// `required_approvers` schvalovateľov; vydavok presne na prahom alebo
    /// pod ním potrebuje jedného (aspoň jeden je vždy — seoschválenie zakázané).
    pub required_over: i64,
    pub required_approvers: i64,
}

/// **Pravidlo jednej hodnoty politiky** — to isté číslo, ktoré platí pri
/// čítaní (`policy_raw`) aj pri **zápise** (`book_setting_set`, **WI 278**).
///
/// Prečo je to samostatná funkcia: kým bol `fin_setting` write-less, pravidlo
/// žilo vnútri `policy_raw`. Od WI 278 ho potrebuje aj validačná cesta, a
/// **druhé miesto, kde sa rozhoduje o rozsahu, je zakázané** — druhá kópia
/// rozsahu by sa raz rozšla s tou prvou a zápis by prijal hodnotu, ktorú
/// čítanie odmietne (D-37: jedno pravidlo, dve tváre tej istej správy).
/// Rozsah je tu **jediný zdroj**; `policy_raw` ho už len volá.
///
/// Kód je `expense_policy_invalid` (nie nový kód): tá istá neplatná hodnota
/// je tá istá chyba, či si ju všimne čítanie alebo zápis.
pub fn parse_policy_value(key: &str, value: &str) -> Result<i64, String> {
    let num = value.parse::<i64>().ok();
    match key {
        KEY_REQUIRED_OVER => num.filter(|n| *n >= 0).ok_or_else(|| {
            format!(
                "expense_policy_invalid: kľúč {KEY_REQUIRED_OVER} má hodnotu '{value}' — očakávam nezáporné celé číslo v minor units"
            )
        }),
        KEY_REQUIRED_APPROVERS => num.filter(|n| *n >= 1).ok_or_else(|| {
            format!(
                "expense_policy_invalid: kľúč {KEY_REQUIRED_APPROVERS} má hodnotu '{value}' — očakávam celé číslo ≥ 1"
            )
        }),
        other => Err(format!(
            "expense_policy_invalid: kľúč '{other}' nie je kľúč politiky výdavkov \
             (len {KEY_REQUIRED_OVER} a {KEY_REQUIRED_APPROVERS})"
        )),
    }
}

/// Prečíta a **parsuje hlasne** politiku knihy. Chyba vrátená ako `String`
/// s kódom — brána z neho robí `ModuleOpError`, aplikácia `StoreError`;
/// pravidlo je na jednom mieste, dve tváre tej istej správy (D-37).
/// Rozsah hodnoty **neprepisuje** — volá [`parse_policy_value`], ten istý
/// parser, ktorý volá write-cesta WI 278.
///
/// **WI 278:** `pub` — read-cesta politiky je to, čím sa zápis overuje
/// (test `wi278_zapís_a_návrat_politiky_sedi` číta touto funkciou, nie
/// vlastným dotazom; druhý čítač by bol druhá pravda).
pub fn policy_raw(conn: &Connection, book_id: &str) -> Result<Policy, String> {
    let read = |key: &str| -> Result<Option<String>, String> {
        conn.query_row(
            "SELECT value FROM fin_setting WHERE book_id = ?1 AND key = ?2",
            params![book_id, key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| format!("expense_policy_invalid: {key}: {e}"))
    };
    let over = read(KEY_REQUIRED_OVER)?;
    let approvers = read(KEY_REQUIRED_APPROVERS)?;
    let required_over = match over {
        None => 0,
        Some(v) => parse_policy_value(KEY_REQUIRED_OVER, &v)?,
    };
    let required_approvers = match approvers {
        None => DEFAULT_REQUIRED_APPROVERS,
        Some(v) => parse_policy_value(KEY_REQUIRED_APPROVERS, &v)?,
    };
    Ok(Policy {
        required_over,
        required_approvers,
    })
}

/// Počet schvalovateľov pre sumu: **strictly greater** nad prahom (dedičstvo
/// konvencie hranice z WI 264 — vydavok presne na prahom ešte prah „neprekročil“).
/// V i64 bez pretečenia: sčítanie
/// tu nie je, len porovnanie.
pub fn required_approvers_for(amount_minor: i64, policy: Policy) -> i64 {
    if amount_minor > policy.required_over {
        policy.required_approvers
    } else {
        1
    }
}

// --- odvodenie statusu (zdroj pravdy: rozhodnutia) -------------------------

/// Odvodený status vydavku **vo write-ceste** (z cache-stĺpca + počtov
/// rozhodnutí). Od WI 403 (rozhodnutie #4820) je to **jediné** odvodenie
/// statusu: doménová `derive_status` z WI 264 bola zmazaná spolu s mŕtvym
/// rebríkom, toto je SQL-vrstvový pomocník write-cesty. `stored_status` je
/// stĺpec `status` — jediný neodzvoditeľný údaj, ktorý v ňom môže stáť, je
/// `'cancelled'` (zrušenie je udalosť z `expense_update`, nie rozhodnutie
/// schvalovateľa; DDL to pripúšťa v CHECK). Inak platí: **jedno zamietnutie
/// vyhráva** (karta: „ANY single 'rejected' → 'rejected', one-rejection-wins“),
/// inak `approved` pri dosiahnutom počte, inak `pending`.
pub fn derive_status_from_counts(
    stored_status: &str,
    approved: i64,
    rejected: i64,
    required: i64,
) -> &'static str {
    if stored_status == "cancelled" {
        "cancelled"
    } else if rejected > 0 {
        "rejected"
    } else if approved >= required {
        "approved"
    } else {
        "pending"
    }
}

/// **WI 289:** po zápise politiky (`book_setting_set`, WI 278) sa cache-stĺpec
/// `status` prepočíta **tou istou funkciou** — [`derive_status_from_counts`].
///
/// ## Prečo existuje
/// Stĺpec je cache (karta WI 267: „status column is a CACHE“), ale **výpis**
/// aj položka výpisu z neho čítajú priamo (`rest_expenses.rs`: `e.status = ?2`
/// a `:97`). Write-cesta ho prepisuje len pri rozhodnutí (`apply_approve`) a
/// pri zrušení (`apply_update` → `'cancelled'`). Zmena `required_approvers` /
/// `required_over` preto nechala frontu a výpis hlásať status, ktorý už
/// nezodpovedal rozhodnutiam — až do ďalšieho rozhodnutia alebo rebuildu
/// projekcie. Ten status preodvodí a politiku pri tom číta z hodnoty, ktorú
/// v tom mieste logu obnovila operácia `book_setting_set` — `fin_setting`
/// už neprežíva wipe, mažie ju a stavia z logu (WI 372, #5799).
///
/// ## Ktoré riadky (vedome nie všetky)
/// Iba `status IN ('pending','approved')` — presne tie, ktorých odvodený
/// status závisí od `required_approvers`/`required_over` (cez
/// [`required_approvers_for`]). `rejected` a `cancelled` sa **nedotýkame**:
/// - `cancelled` je udalosť z `expense_update`, nie rozhodnutie — funkcia ho
///   vracia pred akýmkoľvek počtom hlasov (riadok 553: `stored_status ==
///   "cancelled"`);
/// - `rejected` drží, lebo jedno zamietnutie vyhráva bez ohľadu na `required`
///   (riadok 555: `rejected > 0`) a rozhodnutia sú append-only — zamietnutie
///   zo zdroja pravdy nikdy nezmizne, prepočet by bol tautológia.
///
/// Neprepisovať mŕtve riadky je istota navyše: derivácia by vrátila tú istú
/// hodnotu, ale cache meníme len tam, kde sa môže mýliť.
///
/// ## Jedna definícia (D-64)
/// `required` počíta [`required_approvers_for`] nad [`policy_raw`] — ten istý
/// parser, ten istý prah, tá istá **strictly-greater** hranica ako write-cesta.
/// `approved`/`rejected` sú `COUNT` nad `fin_expense_approval`, teda nad
/// zdrojom pravdy; operácia **nepidá ani nemaže žiadne rozhodnutie**.
///
/// ## Čo nerobí
/// - **Nesyntetizuje pohyb.** Rozhodnutie, ktoré nedovŕšilo, nemá `account_id`
///   (brána ho vyžaduje až pri dovŕšení, `expense_account_required`); politika
///   účet nemá a vynútiť ho tu by znamenalo druhú peňažnú cestu mimo
///   rozhodnutia (D-64). Po znížení prahu sa výdavok stáva `approved` s
///   `tx_id` NULL — doklad bez pohybu rieši až kartu o dovŕšení, nie táto.
/// - **Nemení `version`.** `version` je token optimistickej konkurencie
///   *expense* operácií (`expected_version` pri update/approve); prepis cache
///   cudzou operáciou by masovo zneplatnil tokeny klientov, ktorí nič
///   nespravili. Brána stĺpec nikdy nečíta ako pravdu, takže správność
///   rozhodovania na `version` nezávisí.
/// - **Nie je migrácia.** Stĺpec existuje od `MIGRATION_V19` (slot 19,
///   D-153); mení sa len aplikácia — preto žiadny bump
///   `FIN_SCHEMA_VERSION`/`FIN_PROJECTION_VERSION` a žiadny nový `OP_TYPES`.
///
/// ## Transactionalita
/// Volá ju `book_setting::apply`, teda vnútri `apply_op`, ktoré REST `submit`
/// aj WS cesta držia v **tej istej SQLite transakcii** ako append + `gate_op`.
/// Čitateľ nikdy nevidí novú politiku so starými statusmi: buď prejde upsert
/// aj prepočet, alebo ani jedno (rovnaká doktrína ako „zlyhanie zroluje aj
/// vložený záznam“, D-37).
pub fn recompute_status_cache(conn: &Connection, book_id: &str) -> Result<usize, StoreError> {
    let policy = policy_raw(conn, book_id).map_err(super::sql_err)?;
    let rows = {
        let mut stmt = conn.prepare(
            "SELECT e.expense_id, e.amount_minor, e.status, \
                    (SELECT COUNT(*) FROM fin_expense_approval a \
                      WHERE a.book_id = e.book_id AND a.expense_id = e.expense_id \
                        AND a.decision = 'approved'), \
                    (SELECT COUNT(*) FROM fin_expense_approval a \
                      WHERE a.book_id = e.book_id AND a.expense_id = e.expense_id \
                        AND a.decision = 'rejected') \
             FROM fin_expense e \
             WHERE e.book_id = ?1 AND e.status IN ('pending','approved')",
        )?;
        let rows = stmt
            .query_map(params![book_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut changed = 0usize;
    for (expense_id, amount_minor, stored_status, approved, rejected) in rows {
        let required = required_approvers_for(amount_minor, policy);
        let derived = derive_status_from_counts(&stored_status, approved, rejected, required);
        if derived != stored_status {
            conn.execute(
                "UPDATE fin_expense SET status = ?1 WHERE book_id = ?2 AND expense_id = ?3",
                params![derived, book_id, expense_id],
            )?;
            changed += 1;
        }
    }
    Ok(changed)
}

// --- deterministický tx_id -------------------------------------------------

/// `tx_id` schvaleného vydavku: **deterministicky** odvodený z ID vydavku,
/// nikdy `now()` (D-35). UUIDv5-layout nad blake3 digestom — presne ten istý
/// vzor ako `transfer_link::link_id` (sha1 crate nie je priamou závislosťou
/// a `Cargo.toml` sa tohto rezu nedotýka; karta píše „e.g. UUIDv5“).
/// Rebuild z logu dostane **tý istý** riadok, lebo digest je funkcia ID.
pub fn expense_tx_id(book_id: &str, expense_id: &str) -> String {
    let digest = blake3::hash(format!("{book_id}\x1ffin_expense_tx\x1f{expense_id}").as_bytes());
    let src = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&src[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    super::format_uuid(&u)
}

/// **WI 541 (F20-G):** nájdi výdavok, ktorého odvodená transakcia je `tx_id`
/// (pointer `fin_expense.tx_id` — väzba výdavok↔pohyb, D-174). Pre guard v
/// `accounts::gate`, ktorý zakazuje kôš (`txn_delete`) na transakcii
/// odvodenenej z výdavku. `None` = `tx_id` nepatrí žádnému výdavku (manažérska
/// transakcia). Chyba SQL → `ModuleOpError` (rovnaký vzor ako `accounts::tx_row`;
/// D-37: jedno miesto pre čítanie väzby).
pub fn find_expense_by_tx_id(
    conn: &Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<Option<String>, ModuleOpError> {
    conn.query_row(
        "SELECT expense_id FROM fin_expense WHERE book_id = ?1 AND tx_id = ?2",
        params![book_id, tx_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Minor units → kanonická desatinná reťazcová suma pre `apply_txn_create`
/// (ten istý formát, čo posiela klient pri `txn_create`; `amount_to_minor`
/// je jej inverznia). Znamienko: vydavok je **výdaj** → záporná suma.
fn minor_to_amount(minor: i64, scale: u8) -> String {
    let neg = minor < 0;
    let a = minor.unsigned_abs();
    let s = scale.min(8) as usize;
    let div = 10u64.pow(s as u32);
    let whole = a / div;
    let frac = a % div;
    let body = if s == 0 {
        format!("{whole}")
    } else {
        format!("{whole}.{frac:0>s$}")
    };
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

// --- tvary (bez prístupu k DB) ---------------------------------------------

const MAX_PURPOSE: usize = 500;
const MAX_RECEIPT_REF: usize = 200;

/// `purpose`: povinny neprazdny retazec bez riadiacych znakov, strop 500.
/// Ukladane **orezane** — brana aj aplikacia pracuju s tou istou hodnotou.
fn req_purpose(data: &Value) -> Result<String, ModuleOpError> {
    let s = req_str(data, "purpose")?;
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_PURPOSE {
        return Err(ModuleOpError::new(format!(
            "expense_purpose: purpose musi byt 1..{MAX_PURPOSE} znakov (vratane medzier)"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ModuleOpError::new(
            "expense_purpose: purpose nesmie obsahovat riadiace znaky",
        ));
    }
    Ok(trimmed.to_string())
}

fn opt_receipt_ref(data: &Value) -> Result<Option<String>, ModuleOpError> {
    match data.get("receipt_ref") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > MAX_RECEIPT_REF {
                return Err(ModuleOpError::new(format!(
                    "expense_receipt_ref: receipt_ref ma max {MAX_RECEIPT_REF} znakov"
                )));
            }
            if trimmed.chars().any(char::is_control) {
                return Err(ModuleOpError::new(
                    "expense_receipt_ref: receipt_ref nesmie obsahovat riadiace znaky",
                ));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(ModuleOpError::new(
            "expense_receipt_ref: receipt_ref musi byt retazec alebo null",
        )),
    }
}

/// Mena: 3 velke pismena (rovnake pravidlo ako `invoice_currency` — tvar,
/// nie existence v registri). Zhoda s menou knihy je **stav** a stráži ju
/// brána (`expense_currency_mismatch`).
fn req_currency(data: &Value) -> Result<String, ModuleOpError> {
    let s = req_str(data, "currency")?;
    if s.len() != 3 || !s.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(ModuleOpError::new(
            "expense_currency: currency musí byť 3 veľké písmená (ISO 4217)",
        ));
    }
    Ok(s.to_string())
}

/// `amount_minor` ako JSON integer (nikdy float, D-35) a **kladny**. Nula aj
/// zaporna hodnota padaju na ten isty menovity kod `expense_amount_positive`
/// (karta: test `wi267_zaporny_nulovy_amount_hlasny_expense_amount_positive`);
/// sprava lisi nulovy a zaporny pripoj, aby klient vedel, co opravit.
fn req_amount_positive(data: &Value) -> Result<i64, ModuleOpError> {
    let n = data
        .get("amount_minor")
        .and_then(Value::as_i64)
        .ok_or_else(|| ModuleOpError::new("expense_amount_positive: amount_minor musi byt cele cislo"))?;
    if n == 0 {
        return Err(ModuleOpError::new(
            "expense_amount_positive: amount_minor je nula — nulovy vydavok nema vyznam",
        ));
    }
    if n < 0 {
        return Err(ModuleOpError::new(format!(
            "expense_amount_positive: amount_minor musi byt kladny, prišlo {n}"
        )));
    }
    Ok(n)
}

fn req_hex64(data: &Value, key: &str, code: &str) -> Result<String, ModuleOpError> {
    let s = req_str(data, key)?;
    if !super::is_hex64(s) {
        return Err(ModuleOpError::new(format!(
            "{code}: {key} musi byt hex 64 znakov (account id)"
        )));
    }
    Ok(s.to_string())
}

/// Volitelny UUID stlpec: chýba/null = NULL, inak UUID lowercase (tvar).
fn opt_uuid(data: &Value, key: &str) -> Result<Option<String>, ModuleOpError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if !super::is_uuid(s) {
                return Err(ModuleOpError::new(format!(
                    "fin.op: data.{key} musi byt UUID (lowercase)"
                )));
            }
            Ok(Some(s.clone()))
        }
        Some(_) => Err(ModuleOpError::new(format!(
            "fin.op: data.{key} musi byt retazec alebo null"
        ))),
    }
}

/// `trashed_on` (D-09: kos je stav): datum YYYY-MM-DD, null = obnova.
fn opt_trashed_on(data: &Value) -> Result<Option<String>, ModuleOpError> {
    match data.get("trashed_on") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if !super::accounts::is_iso_date(s) {
                return Err(ModuleOpError::new(
                    "expense_trashed_on: trashed_on musi byt ISO datum YYYY-MM-DD",
                ));
            }
            Ok(Some(s.clone()))
        }
        Some(_) => Err(ModuleOpError::new(
            "expense_trashed_on: trashed_on musi byt retazec alebo null",
        )),
    }
}

fn req_decision(data: &Value) -> Result<String, ModuleOpError> {
    let s = req_str(data, "decision")?;
    if !matches!(s, "approved" | "rejected") {
        return Err(ModuleOpError::new(
            "expense_decision: decision musi byt 'approved' alebo 'rejected'",
        ));
    }
    Ok(s.to_string())
}

/// Dovod zamietnutia je **povinny** pri `rejected` (karta: zamietnutie bez
/// dovodu je neuplatnitelne rozhodnutie). Pri `approved` je volitelny.
fn check_reason_shape(data: &Value) -> Result<(), ModuleOpError> {
    let decision = req_decision(data)?;
    if decision == "rejected" {
        let reason = data
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if reason.is_empty() {
            return Err(ModuleOpError::new(
                "expense_rejection_reason_required: zamietnutie vyzaduje neprazdny reason",
            ));
        }
    }
    Ok(())
}

/// Validacia **tvaru** — vola `parse_op_in`, teda WS aj REST (D-37).
/// Stav a rola su az v `gate`.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "expense_create" => {
            req_uuid(data, "expense_id")?;
            req_hex64(data, "requester_id", "expense_requester")?;
            req_amount_positive(data)?;
            req_currency(data)?;
            opt_uuid(data, "category_id")?;
            opt_uuid(data, "payee_id")?;
            req_purpose(data)?;
            opt_receipt_ref(data)?;
            reject_unknown_keys(
                data,
                &[
                    "expense_id",
                    "requester_id",
                    "amount_minor",
                    "currency",
                    "category_id",
                    "payee_id",
                    "purpose",
                    "receipt_ref",
                ],
                mode,
            )?;
        }
        "expense_update" => {
            req_uuid(data, "expense_id")?;
            if data.get("purpose").is_some() {
                req_purpose(data)?;
            }
            opt_receipt_ref(data)?;
            opt_uuid(data, "category_id")?;
            opt_uuid(data, "payee_id")?;
            opt_trashed_on(data)?;
            // `status` je na update povoleny len ako **zrusenie** —
            // `approved`/`rejected` sa odvodia z rozhodnuti a `pending`
            // nie je ciel, ktovy by klient mohol vynutit (karta: status je
            // cache). Zmena meny, sumy, zadavatela ani prijemcu sa nepodporuje:
            // nie su v zozname povolenych klučov → `unknown_field`.
            if let Some(s) = data.get("status") {
                if s.as_str() != Some("cancelled") {
                    return Err(ModuleOpError::new(
                        "expense_status: na expense_update je status povoleny len 'cancelled' \
                         (approved/rejected sa odvodia z rozhodnuti schvalovatelov)",
                    ));
                }
            }
            reject_unknown_keys(
                data,
                &[
                    "expense_id",
                    "purpose",
                    "receipt_ref",
                    "category_id",
                    "payee_id",
                    "trashed_on",
                    "status",
                ],
                mode,
            )?;
        }
        "expense_approve" => {
            req_uuid(data, "expense_id")?;
            req_decision(data)?;
            check_reason_shape(data)?;
            // `account_id` je tvarovo volitelny (zamietnutie ho nepotrebuje);
            // brana ho vyzada, ak toto rozhodnutie **spina** schvalenie
            // (`expense_account_required`) — bez uctu nie je vytvoritelny pohyb.
            opt_uuid(data, "account_id")?;
            if let Some(r) = data.get("reason") {
                if !r.is_null() {
                    let s = req_str(data, "reason")?;
                    if s.chars().count() > MAX_PURPOSE {
                        return Err(ModuleOpError::new(format!(
                            "expense_reason: reason ma max {MAX_PURPOSE} znakov"
                        )));
                    }
                }
            }
            reject_unknown_keys(
                data,
                &["expense_id", "decision", "reason", "account_id"],
                mode,
            )?;
        }
        _ => {}
    }
    Ok(())
}

// --- citanie projekcie (brana aj aplikacia) --------------------------------

struct ExpenseRow {
    requester_id: String,
    amount_minor: i64,
    status: String,
    version: i64,
    trashed_on: Option<String>,
}

fn expense_row(conn: &Connection, book_id: &str, expense_id: &str) -> Result<Option<ExpenseRow>, ModuleOpError> {
    conn.query_row(
        "SELECT requester_id, amount_minor, status, version, trashed_on \
         FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
        params![book_id, expense_id],
        |r| {
            Ok(ExpenseRow {
                requester_id: r.get(0)?,
                amount_minor: r.get(1)?,
                status: r.get(2)?,
                version: r.get(3)?,
                trashed_on: r.get(4)?,
            })
        },
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))
}

/// **Jediná definícia počtov rozhodnutí** (WI 286, D-64). Druhá kópia tej
/// istej dvojice `SELECT COUNT(*)` — doteraz inline v `apply_approve` — bola
/// druhá pravda o tom istom údaji a tým pádom len časovaná bomba; zrušená a
/// obe cesty (brána aj aplikácia) čítajú touto funkciou. REST vrstva
/// (`rest_expenses`: výpis aj detail) volá **tú istú** funkciu, takže
/// čísla na drôte sú tie isté, ktoré počíta brána (stráž
/// `wi286_pocty_sedi_v_zozname_aj_v_detaili`).
///
/// Vracia `(approved, rejected)`; `rusqlite::Result`, aby volajúci
/// (brána = `ModuleOpError`, aplikácia = `StoreError`, REST = `ApiError`)
/// mapoval chybu svojím kanálom — pravidlo ostáva na jednom mieste,
/// dve tváre tej istej správy (D-37).
pub fn decision_counts(
    conn: &Connection,
    book_id: &str,
    expense_id: &str,
) -> rusqlite::Result<(i64, i64)> {
    conn.query_row(
        "SELECT \
           (SELECT COUNT(*) FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2 AND decision = 'approved'), \
           (SELECT COUNT(*) FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2 AND decision = 'rejected')",
        params![book_id, expense_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

fn approver_decided(conn: &Connection, book_id: &str, expense_id: &str, approver: &str) -> Result<bool, ModuleOpError> {
    conn.query_row(
        "SELECT 1 FROM fin_expense_approval WHERE book_id = ?1 AND expense_id = ?2 AND approver_id = ?3",
        params![book_id, expense_id, approver],
        |_| Ok(true),
    )
    .optional()
    .map(|o| o.is_some())
    .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))
}

fn book_currency(conn: &Connection, book_id: &str) -> Result<String, ModuleOpError> {
    conn.query_row(
        "SELECT currency FROM fin_book WHERE book_id = ?1",
        params![book_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))?
    .ok_or_else(|| ModuleOpError::new("book_not_found: kniha neexistuje"))
}

/// Referencia na prijemcu: existuje a nie je v kosu — inak `payee_not_found`
/// (karta definuje pre obe vetvy jeden kod, rovnako ako
/// `counterparty_not_found` pri fakturach; klient sa rozhoduje podla kodu).
fn check_payee(conn: &Connection, book_id: &str, id: &str) -> Result<(), ModuleOpError> {
    let active: Option<i64> = conn
        .query_row(
            "SELECT active FROM fin_payee WHERE book_id = ?1 AND payee_id = ?2",
            params![book_id, id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))?;
    match active {
        None => Err(ModuleOpError::new(format!(
            "payee_not_found: príjemca {id} v knihe neexistuje"
        ))),
        Some(0) => Err(ModuleOpError::new(format!(
            "payee_not_found: príjemca {id} je v koši (zrušený príjemca sa nedá priradiť)"
        ))),
        Some(_) => Ok(()),
    }
}

fn check_refs(conn: &Connection, op: &FinOp) -> Result<(), ModuleOpError> {
    if let Some(id) = op.data.get("category_id").and_then(Value::as_str) {
        categories::check_category_ref(conn, &op.book_id, Some(&Value::String(id.to_string())))?;
    }
    if let Some(id) = op.data.get("payee_id").and_then(Value::as_str) {
        check_payee(conn, &op.book_id, id)?;
    }
    Ok(())
}

// --- brana (stav + rola; WS aj REST tou istou funkciou, D-37) --------------

pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_expense_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnake citanie role ako `accounts::gate` / `invoices::gate` — ina
    // cesta by mohla povolit nieco, co druha zamietla (D-37).
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        // vydavky **spravuje** Vlastnik/Spravca (karta: write routes → 403
        // `not_manager`); `rest_accounts::require_action` ich rozpozna ako
        // manage-op (`is_manage_expense_op`), takže WS aj REST hlásia ten
        // istý kód.
        return Err(ModuleOpError::new(format!(
            "not_manager: rola {role} nesmie {action} (vydavky spravuje len Vlastnik/Spravca)"
        )));
    }

    match action {
        "expense_create" => {
            let id = req_uuid(&op.data, "expense_id")?;
            if expense_row(conn, &op.book_id, &id)?.is_some() {
                return Err(ModuleOpError::new("expense_exists: expense_id sa uz pouziva"));
            }
            // mena knihy: vydavok je peniaz knihy (rovnaka ucta ako
            // `check_amount_data` pri uctoch — D-35 drzi sumy v minor units
            // meny knihy, ina mena by ticho zmiesala skaly).
            let want = book_currency(conn, &op.book_id)?;
            let given = req_currency(&op.data)?;
            if given != want {
                return Err(ModuleOpError::new(format!(
                    "expense_currency_mismatch: kniha je v mene {want}, vydavok nesie {given}"
                )));
            }
            check_refs(conn, op)?;
        }
        "expense_update" => {
            let id = req_uuid(&op.data, "expense_id")?;
            let Some(row) = expense_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("expense_not_found: výdavok neexistuje"));
            };
            // **verzia je povinna vzdy** (karta: test
            // `wi267_expense_update_bez_expected_version_hlasny_expense_version_conflict`
            // — absentcia aj neszhoda maju ten isty kod).
            match op.expected_version {
                Some(v) if v == row.version => {}
                Some(v) => {
                    return Err(ModuleOpError::new(format!(
                        "expense_version_conflict: vydavok je na verzii {}, operacia cakala {v}",
                        row.version
                    )))
                }
                None => {
                    return Err(ModuleOpError::new(format!(
                        // **Slovo `expected_version` v sprave nesmie stojat:**
                        // `REJECT_CODES` obsahuje tento head skôr a prve
                        // `contains` vyhráva (D-126) — doménové odmietnutie
                        // by dostalo kód `expected_version`, nie
                        // `expense_version_conflict`.
                        "expense_version_conflict: expense_update vyzaduje ocakavanu verziu obalky (vydavok je na verzii {})",
                        row.version
                    )))
                }
            }
            // kos (F18c): editacia v kosu je `expense_trashed`, okrem obnovy
            // (`trashed_on: null`).
            let obnovuje = matches!(op.data.get("trashed_on"), Some(Value::Null));
            if row.trashed_on.is_some() && !obnovuje {
                return Err(ModuleOpError::new(format!(
                    "expense_trashed: výdavok {id} je v koši (od {}) — editácia je zakázaná, obnovte ho (trashed_on: null)",
                    row.trashed_on.unwrap_or_default()
                )));
            }
            // **status sa nikdy necita z stlpca ako pravda** — odvodi sa.
            let policy = policy_raw(conn, &op.book_id).map_err(ModuleOpError::new)?;
            let (approved, rejected) = decision_counts(conn, &op.book_id, &id)
                .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))?;
            let required = required_approvers_for(row.amount_minor, policy);
            let derived = derive_status_from_counts(&row.status, approved, rejected, required);
            // Zmena udajov (purpose/referencie/zrusenie) sa dava len do
            // `pending`. Obnova z kosu meni len `trashed_on` — ta je povolená
            // z akehokolvek stavu (D-09: kos je iny rozmer).
            let edits = op.data.get("purpose").is_some()
                || op.data.get("receipt_ref").is_some()
                || op.data.get("category_id").is_some()
                || op.data.get("payee_id").is_some()
                || op.data.get("status").is_some();
            if edits && derived != "pending" {
                return Err(ModuleOpError::new(format!(
                    "expense_status_terminal: vydavok je '{derived}' (odvodené z rozhodnuti) — udaje sa menit nedaju"
                )));
            }
            check_refs(conn, op)?;
        }
        "expense_approve" => {
            let id = req_uuid(&op.data, "expense_id")?;
            let Some(row) = expense_row(conn, &op.book_id, &id)? else {
                return Err(ModuleOpError::new("expense_not_found: výdavok neexistuje"));
            };
            if row.trashed_on.is_some() {
                return Err(ModuleOpError::new(format!(
                    "expense_trashed: výdavok {id} je v koši (od {}) — rozhodovanie je zakázané",
                    row.trashed_on.unwrap_or_default()
                )));
            }
            // **Samosechvalenie zakazane (karta, 403):** SQLite nedokaze
            // viazat `approver_id == requester_id` (dva stlpce, zaden az pri
            // operacii), preto to straze vyhradne brana.
            if author == row.requester_id {
                return Err(ModuleOpError::new(
                    "expense_self_approval_forbidden: zadavatel si nemoze schvalit vlastny vydavok",
                ));
            }
            // **Jedno rozhodnutie per schvalovatel, FINALNE** (PK tabulky je
            // poistka, brana hlasi hlasne a skor).
            if approver_decided(conn, &op.book_id, &id, author)? {
                return Err(ModuleOpError::new(
                    "expense_duplicate_approver: toto uz o tomto vydavku rozhodol — druhe kolo nie je",
                ));
            }
            // **Stav sa odvodi, stlpec sa necita.** (Karta: gate recomputes,
            // never trusts the column.)
            let policy = policy_raw(conn, &op.book_id).map_err(ModuleOpError::new)?;
            let (approved, rejected) = decision_counts(conn, &op.book_id, &id)
                .map_err(|e| ModuleOpError::new(format!("vydavky: {e}")))?;
            let required = required_approvers_for(row.amount_minor, policy);
            let derived = derive_status_from_counts(&row.status, approved, rejected, required);
            if derived != "pending" {
                return Err(ModuleOpError::new(format!(
                    "expense_status_terminal: vydavok je '{derived}' (odvodené z rozhodnuti) — rozhodovanie je ukoncene"
                )));
            }
            // Ak toto rozhodnutie **spina** schvalenie, musi nesiet uct, na
            // ktory sa pohyb vytvori — bez neho by schvaleny vydavok bol
            // doklad bez pohybu (karta: schvaleny vydavok vytvori
            // fin_transaction).
            let decision = req_decision(&op.data)?;
            if decision == "approved" && approved + 1 >= required {
                let account_id = opt_uuid(&op.data, "account_id")?
                    .ok_or_else(|| ModuleOpError::new(
                        "expense_account_required: schvalenie, ktore dovrsuje vydavok, vyzaduje account_id (uct, na ktory sa vytvori pohyb)",
                    ))?;
                let scale = super::accounts::account_scale_opt(conn, &op.book_id, &account_id)
                    .map_err(|e| ModuleOpError::new(e.to_string()))?;
                if scale.is_none() {
                    return Err(ModuleOpError::new(format!(
                        "account_not_found: účet {account_id} v knihe neexistuje"
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

// --- aplikacia (cista deterministicka funkcia logu, D-35) ------------------

pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "expense_create" => apply_create(conn, op),
        "expense_update" => apply_update(conn, op),
        "expense_approve" => apply_approve(conn, op),
        _ => Ok(()),
    }
}

fn text_of(op: &FinOp, key: &str) -> Result<String, StoreError> {
    op.data
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| super::sql_err(format!("vydavky: data.{key} chyba")))
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    // Vsetky hodnoty prichadzaju z `op` — ziadne `now()` (D-35). `purpose`
    // je orezany uz tvarovou validaciou; ukladame orezanu hodnotu, ktoru
    // brana videla.
    let purpose = op
        .data
        .get("purpose")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let receipt_ref = op
        .data
        .get("receipt_ref")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    conn.execute(
        "INSERT INTO fin_expense (book_id, expense_id, requester_id, amount_minor, currency, \
                category_id, payee_id, purpose, receipt_ref, status, tx_id, trashed_on, \
                created_at, created_by, version) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'pending',NULL,NULL,?10,?11,1)",
        params![
            op.book_id,
            text_of(op, "expense_id")?,
            text_of(op, "requester_id")?,
            op.data
                .get("amount_minor")
                .and_then(Value::as_i64)
                .ok_or_else(|| super::sql_err("vydavky: amount_minor chyba"))?,
            text_of(op, "currency")?,
            op.data.get("category_id").and_then(Value::as_str),
            op.data.get("payee_id").and_then(Value::as_str),
            purpose,
            receipt_ref,
            op.ts,
            op.by,
        ],
    )?;
    Ok(())
}

/// Parcialny update: kluč, ktory v `data` **nie je**, sa nemeni; `null`
/// vymazatelny stlpec vymaze. Zrusenie je `status: "cancelled"`. Verzia
/// vzdy incrementuje (brana ju strazila cez `expected_version`).
fn apply_update(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "expense_id")?;
    let mut sets: Vec<String> = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let mut push_text = |col: &str, val: String| {
        args.push(val);
        // poradie placeholderov = poradie argumentov v `all`: texty prvé,
        // potom `book_id` a `expense_id` v WHERE
        sets.push(format!("{col} = ?{}", args.len()));
    };
    if let Some(p) = op.data.get("purpose").and_then(Value::as_str) {
        push_text("purpose", p.trim().to_string());
    }
    if op.data.get("receipt_ref").is_some() {
        let v = op
            .data
            .get("receipt_ref")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        args.push(v.unwrap_or_default());
        // prazdny retazec = NULL (konvencia `meta_text`: null aj absentcia
        // znamena „bez referencie“, ulozene NULL)
        sets.push(format!("receipt_ref = NULLIF(?{}, '')", args.len()));
    }
    if op.data.get("category_id").is_some() {
        let v = op.data.get("category_id").and_then(Value::as_str).unwrap_or("");
        args.push(v.to_string());
        sets.push(format!("category_id = NULLIF(?{}, '')", args.len()));
    }
    if op.data.get("payee_id").is_some() {
        let v = op.data.get("payee_id").and_then(Value::as_str).unwrap_or("");
        args.push(v.to_string());
        sets.push(format!("payee_id = NULLIF(?{}, '')", args.len()));
    }
    if op.data.get("trashed_on").is_some() {
        let v = op.data.get("trashed_on").and_then(Value::as_str).unwrap_or("");
        args.push(v.to_string());
        sets.push(format!("trashed_on = NULLIF(?{}, '')", args.len()));
    }
    if op.data.get("status").is_some() {
        // tvar strazil, ze jedina povolena hodnota je 'cancelled'
        sets.push("status = 'cancelled'".to_string());
    }
    sets.push("version = version + 1".to_string());
    let sql = format!(
        "UPDATE fin_expense SET {} WHERE book_id = ?{} AND expense_id = ?{}",
        sets.join(", "),
        args.len() + 1,
        args.len() + 2
    );
    let mut all: Vec<&dyn rusqlite::ToSql> = args.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
    all.push(&op.book_id);
    all.push(&id);
    conn.execute(&sql, all.as_slice())?;
    Ok(())
}

fn apply_approve(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let id = text_of(op, "expense_id")?;
    let decision = text_of(op, "decision")?;
    let reason = op
        .data
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    // **append-only, PK je invariant** (jeden schvalovatel = jedno
    // rozhodnutie). Brana duplicitu zamietla skôr; `INSERT` bez IGNORE drzi
    // invariant aj pri priamom zapise do projekcie.
    conn.execute(
        "INSERT INTO fin_expense_approval (book_id, expense_id, approver_id, decision, reason, decided_at) \
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![op.book_id, id, op.by, decision, reason, op.ts],
    )?;

    let row = conn
        .query_row(
            "SELECT requester_id, amount_minor, status, tx_id FROM fin_expense \
             WHERE book_id = ?1 AND expense_id = ?2",
            params![&op.book_id, &id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| super::sql_err("vydavky: rozhodnutie k neexistujucemu vydavku"))?;
    let (_, amount_minor, stored_status, stored_tx) = row;

    // **WI 286 (D-64):** tu stála druhá kópia dvojice `SELECT COUNT(*)`.
    // Zrušená — brána, aplikácia aj REST čítajú počty **tou istou**
    // funkciou `decision_counts`; dva čítače tej istej skutočnosti by sa
    // raz rozšli a číslo na drôte by nebolo to, na ktoré sa brána spoľahla.
    let (approved, rejected) = decision_counts(conn, &op.book_id, &id)?;
    // Politiku citame tu **rovnakou funkciou** ako brana (jedno miesto,
    // D-37). Karta: status je cache odvodeny z rozhodnuti; ak sa konfiguracia
    // knihy zmeni mimo logu, rebuild status **preodvodi** — preto brana
    // stlpec nikdy necita ako pravdu a tento rez zlyha hlasne, ak je kľúč
    // neplatny (zadna ticha vychozia hodnota).
    let policy = policy_raw(conn, &op.book_id).map_err(super::sql_err)?;
    let required = required_approvers_for(amount_minor, policy);
    let new_status = derive_status_from_counts(&stored_status, approved, rejected, required);

    // **WI 303 (D-174): tu sa pohyb peňazí už nevytvára.** Vedľajší účinok
    // bol príčinou meranej chyby karty 303: tento branch sa rozhodoval podľa
    // politiky v čase aplikovania a rebuildový wipe `fin_setting` **vtedy
    // nemazal**
    // — replay preto hodnotí schválenie proti **konečnej** politike a pohyb
    // sa nevytvoril, hoci živá projekcia ho mala (`fin_transaction` 1 → 0).
    // Pohyb je od WI 303 **operácia v logu**: write-cesta appendne
    // `txn_create` pri dovŕšení ([`completing_movement_op`],
    // `rest_accounts::submit_core`) a cache-pointer `tx_id` píše tá istá
    // aplikácia (`accounts::apply_txn_create`), takže replay ho nastaví
    // **bez čítania politiky**. `apply_approve` tu len derivuje cache-status
    // a zachováva existujúci pointer — `stored_tx` sa mení len operáciou.
    // `amount_minor` tu zostáva čítaný: brána aj derivácia prahu ho potrebujú.
    conn.execute(
        "UPDATE fin_expense SET status = ?1, tx_id = ?2, version = version + 1 \
         WHERE book_id = ?3 AND expense_id = ?4",
        params![new_status, stored_tx, op.book_id, id],
    )?;
    Ok(())
}

// --- WI 303 (D-174): pohyb ako operácia, nie vedľajší účinok ---------------

/// **WI 303 (D-174):** deterministické `op_id` pohybu schváleného výdavku.
/// Odvodené od `op_id` **tej schválenia, ktorá dovŕšila prah** — nie od
/// `(book_id, expense_id)`. D-174 to žiada ako poistku: každé budúce
/// dovŕšenie by mapovalo na vlastný pohyb. **Zmeraný stav (karta 303):**
/// dnes je dosiahnuteľné maximálne jedno dovŕšenie, ktoré pohyb vytvára —
/// zamietnutie je terminálne (`derive_status_from_counts`, `rejected > 0`
/// → `rejected`; brána ďalej nepustí žiadne rozhodnutie,
/// `expense_status_terminal`, pinované testom
/// `wi267_jeden_zamietnuty_znamena_zamietnuty_cely_vydavok`). Druhý pokus
/// o dovŕšenie **po zmene prahu** (WI 289 reopen `approved → pending`)
/// síce bránou prejde, ale pohyb nedoplní sonda v
/// [`completing_movement_op`] — invariant „maximálne jeden pohyb na
/// výdavok, navždy" je ošetrený tam, nie deriváciou. Rovnaké schválenie
/// replaynuté či resendnuté s tým istým `op_id` dáva tý istý `op_id`
/// pohybu → `fin_applied_op` deduplikuje (vzor `mmex_import::import_op_id`,
/// blake3 digest, UUID-layout ako [`expense_tx_id`]).
pub fn movement_op_id(book_id: &str, approve_op_id: &str) -> String {
    let digest =
        blake3::hash(format!("{book_id}\x1fwi303:txn_create\x1f{approve_op_id}").as_bytes());
    let src = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&src[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    super::format_uuid(&u)
}

/// **WI 303 (D-174):** ak práve aplikované schválenie výdavok **dovŕšilo**
/// (poaplikačný stav: `status = approved` a pointer `tx_id` je prázdny),
/// zostaví JSON operácie `txn_create`, ktorú write-cesta appendne do
/// ledger kanála knihy a aplikuje v **tej istej** DB transakcii.
/// `None` = schválenie nedovŕšilo, alebo výdavok už pohyb má → pohyb
/// nevzniká (invariant „maximálne jeden účetný pohyb na výdavok, navždy").
///
/// Sonda `tx_id IS NULL` je **idempotencia** posunutá na submit layer:
/// výdavok, ktorý už pohyb má, nedostane druhý ani keby dovŕšil znova
/// (WI 289 reopenuje status, pohyb zostáva). `tx_id` je pritom
/// deterministický digest ID výdavku ([`expense_tx_id`]) — aj keby niekto
/// obišiel sondu, druhý INSERT padne hlasno na PK `(book_id, tx_id)`,
/// nikdy nevznikne druhý riadok potichu.
///
/// **Bránou táto operácia vedome neprechádza:** kontrakt schvaľovacieho
/// endpointu sa nesmie rozšíriť o nové odmietnutia (D-174 „bez zmeny tvaru
/// odpovede") a brána `expense_approve` už pri dovŕšení vyžadovala
/// `account_id` (`expense_account_required`) a existenciu účtu. Tvar
/// operácie stráži `parse_op` Live na write-ceste; klientské `txn_create`
/// s `expense_id` stráži brána `accounts::gate` (WI 303).
pub fn completing_movement_op(
    conn: &Connection,
    approve: &FinOp,
) -> Result<Option<String>, StoreError> {
    let id = text_of(approve, "expense_id")?;
    let (status, tx_ptr, amount_minor, purpose, category_id, payee_id) = conn
        .query_row(
            "SELECT status, tx_id, amount_minor, purpose, category_id, payee_id \
             FROM fin_expense WHERE book_id = ?1 AND expense_id = ?2",
            params![&approve.book_id, &id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| super::sql_err("vydavky: rozhodnutie k neexistujucemu vydavku"))?;
    if status != "approved" || tx_ptr.is_some() {
        return Ok(None);
    }
    let account_id = text_of(approve, "account_id")?;
    let scale = super::accounts::account_scale_opt(conn, &approve.book_id, &account_id)?
        .ok_or_else(|| {
            super::sql_err(format!(
                "expense_account_not_found: účet {account_id} pre schválený výdavok neexistuje"
            ))
        })?;
    let op_json = json!({
        "op_id": movement_op_id(&approve.book_id, &approve.op_id),
        "type": "txn_create",
        "book_id": approve.book_id,
        // čas operácie = čas rozhodnutia z logu, nikdy `now()` (D-35)
        "ts": approve.ts,
        "by": approve.by,
        "data": {
            "tx_id": expense_tx_id(&approve.book_id, &id),
            // WI 303: väzba — `apply_txn_create` ňou píše cache-pointer
            // `fin_expense.tx_id` (replay bez čítania politiky)
            "expense_id": id,
            "account_id": account_id,
            // datum pohybu = cas rozhodnutia z logu, nikdy `now()` (D-35)
            "date": super::rest_accounts::iso_from_secs(approve.ts),
            // vydavok je vydaj → zaporna suma v minor units meny knihy
            "amount": minor_to_amount(-amount_minor, scale),
            "category_id": category_id,
            "payee_id": payee_id,
            "note": purpose,
            "status": "unreconciled",
        },
    })
    .to_string();
    Ok(Some(op_json))
}

// --- feed kontrolneho succtu ------------------------------------------------

/// Vydavky aj ich rozhodnutia su obsah knihy — rebuild, ktory by o nich
/// nic netvrdil, by dal rovnaky sucet pre knihu s vydavkami aj bez nich
/// (rovnaky defekt, ktory meria `wi124_rebuild_z_logu_zahrna_prijemcov`).
/// `fin_setting` v feede **nie je**: je to konfigurácia, nie obsah
/// (D-35/D-59; pozri hlavičku modulu). Z logu obnoviteľná je — operácia
/// `book_setting_set` ju píše a rebuild ju mažie (WI 372, #5799) — ale do
/// definície obsahu to nevstupá.
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_expense",
        "SELECT expense_id, requester_id, amount_minor, currency, category_id, payee_id, \
                purpose, receipt_ref, status, tx_id, trashed_on, created_at, created_by, version \
         FROM fin_expense WHERE book_id = ?1 ORDER BY expense_id",
        14,
    )?;
    feed(
        "fin_expense_approval",
        "SELECT expense_id, approver_id, decision, reason, decided_at \
         FROM fin_expense_approval WHERE book_id = ?1 ORDER BY expense_id, approver_id",
        5,
    )
}

// --- unit testy (cista logika bez DB) --------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expense_tx_id_sedí_deterministicky_a_ma_uuid_layout() {
        let a = expense_tx_id("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222");
        let b = expense_tx_id("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222");
        assert_eq!(a, b, "digest je funkcia ID, nie casu");
        assert!(super::super::is_uuid(&a), "layout UUID: {a}");
        // verzia 5 (UUIDv5-layout) a variant RFC 4122
        let chars: Vec<char> = a.chars().collect();
        assert_eq!(chars[14], '5', "verzia: {a}");
        assert!(matches!(chars[19], '8' | '9' | 'a' | 'b'), "variant: {a}");
        let c = expense_tx_id("11111111-1111-4111-8111-111111111111", "33333333-3333-4333-8333-333333333333");
        assert_ne!(a, c, "ine ID vydavku → iny tx_id");
    }

    #[test]
    fn prah_stricte_vacsiny_rozhoduje() {
        let p = Policy {
            required_over: 1000,
            required_approvers: 3,
        };
        assert_eq!(required_approvers_for(1000, p), 1, "presne na prahom prah neprekrocil");
        assert_eq!(required_approvers_for(1001, p), 3);
        assert_eq!(required_approvers_for(-1, p), 1);
    }

    #[test]
    fn jedno_zamietnutie_vyhrava_a_status_zostava_zruseny() {
        assert_eq!(derive_status_from_counts("pending", 5, 1, 2), "rejected");
        assert_eq!(derive_status_from_counts("pending", 2, 0, 2), "approved");
        assert_eq!(derive_status_from_counts("pending", 1, 0, 2), "pending");
        // zrusenie je udalost, nie rozhodnutie — drzi sa, aj keby boli
        // rozhodnutia v tabulke
        assert_eq!(derive_status_from_counts("cancelled", 9, 0, 2), "cancelled");
        assert_eq!(derive_status_from_counts("cancelled", 0, 1, 2), "cancelled");
    }

    #[test]
    fn minor_to_amount_formátuje_presne_podla_skaly() {
        assert_eq!(minor_to_amount(-1234, 2), "-12.34");
        assert_eq!(minor_to_amount(1234, 2), "12.34");
        assert_eq!(minor_to_amount(100, 2), "1.00");
        assert_eq!(minor_to_amount(7, 0), "7");
        assert_eq!(minor_to_amount(-5, 3), "-0.005");
        // inverznia k `amount_to_minor` (ucetová konvencia)
        for (minor, scale) in [(-1i64, 2), (0, 2), (999999999, 8), (-42, 0)] {
            let s = minor_to_amount(minor, scale);
            let back = super::super::accounts::amount_to_minor(&s, scale, None).unwrap();
            assert_eq!(back, minor, "round-trip {minor} @ {scale} → '{s}' → {back}");
        }
    }
}
