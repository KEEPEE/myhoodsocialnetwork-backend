//! **WI 536 (D-100 OK #6507, možnosť B):** notifikácie schvaľovania —
//! append-only tabuľka `fin_expense_reminder_log` (migrácia **V28**) a doménový
//! beh „vyhodnoť čakajúce výdavky a zapíš upomienku".
//!
//! # Rovnaký vzor ako `fin_reminder_log` (WI 338), iný predmet upomínania
//! Karta 536 meria medzeru: infra upomienok existuje len pre faktúry
//! (`reminders.rs`, `reminder_log.rs`, WI 274/338/344) — nikto neupozorňuje
//! schvaľovateľa na **čakajúci výdavok**. Tento modul je presne tá istá
//! infra atop objektu iného typu:
//! - `INSERT OR IGNORE` + `PRIMARY KEY (book_id, expense_id, generated_on,
//!   channel)` — idempotencia dňa rozhoduje **INSERT** (`changes()` v {0, 1}),
//!   nie predkontrolný SELECT (ponaučenie G2: `INSERT OR IGNORE` ticho
//!   prehltne aj inú chybu constraintu, preto tabuľa **nesmie mať žiadny
//!   iný dosiahnuteľný constraint** — žiadne `CHECK`, žiadny FK);
//! - tabuľka je **mimo logu operácií**: žiadna nová položka `OP_TYPES`,
//!   žiadny `apply_op`, žiadny feed súčtu → `FIN_PROJECTION_VERSION`
//!   **nerastie** (20 ostáva; rovnako `fin_reminder_log` vo WI 338). Rastie
//!   len `FIN_SCHEMA_VERSION` 27 → 28 (nová tabuľa je schéma projekcie);
//! - `generated_on`, nie `sent_on`: riadok vzniká pri **generovaní** a
//!   `sent_on` je `NULL` — odosielanie neexistuje (rovnaká písomná logika
//!   M2 #4201 vo WI 338, karta 536 ju dedí);
//! - `fin_reminder_log` **zostáva bez zmeny** — táto karta je aditívna.
//!
//! # Žiadne druhé pravidlo (D-37)
//! Práh a počet schvaľovateľov sú **len** kľúče `fin_setting`
//! `expense_approval.required_over` / `expense_approval.required_approvers`
//! (WI 402 default 1), čítané `expenses::policy_raw`. Beh neobsahuje inú
//! definíciu „čaká na schválenie": gate je **tá istá strictly-greater
//! podmienka** `amount > required_over`, akou [`expenses::required_approvers_for`]
//! vnútri rozhoduje, že výdavok patrí do režimu `required_approvers`
//! schválení (hranica dedí konvenciu WI 264 — vydavok presne na prahu sa
//! neupomína). Počet schvaľovateľov do textu opäť počíta
//! [`expenses::required_approvers_for`]. Suma do textu prichádza z riadku
//! výdavku (`fin_expense.amount_minor`), nie z nastavenia.
//!
//! # Doména nevidí hodiny
//! Referenčný deň je **parameter** ([`run_for_day`], `today`), nie `now()`
//! vo vnútri (D-35; rovnaký vzor ako `reminder_log::run_for_day`). Hodiny
//! číta jedine REST obal (`rest_expense_reminders`), keď klient nedá
//! `reference`.
//!
//! # Čo riadok nesie pre FE schránku (WI 538)
//! Tvar zrkadlí `fin_reminder_log`: `expense_id` + `generated_on` + `channel`
//! + `message_hash` + `sent_on` (NULL) + `created_at`. **Žiadny snapshot
//! sumy/meny** — suma prichádza z riadka výdavku (`fin_expense`), D-37:
//! druhá kópia sumy v logu by raz s výdavkom nesúhlasila. Upomienka text
//! (subject + text) staví [`build_expense_reminder_text`] a hash ukladá
//! [`reminder_log::message_hash`] — ten istý deterministický hashovač,
//! žiadna druhá kópia (D-37).
//!
//! # Žiadne e-mailové adresy (AC4 karty)
//! Text upomienky aj hash nesú **nikde** e-mailovú adresu ani iný kontakt:
//! uzol notifikačný systém nemá (hlavička `reminders`) a log je audít, nie
//! adresár. Stráž `wi536_text_upomienky_bez_emailu` to meria.
//!
//! # Čistá obnova (D-36) a kôš výdavku
//! Riadky sa viažu na **knihu**, nie na živý výdavok (žiadny FK — SQLite bez
//! `PRAGMA foreign_keys` by FK klamal, precedens `transfer_link`/
//! `fin_reminder_log`). Beh číta len výdavky, ktoré prešli bránou koša
//! (`trashed_on IS NULL`, D-09) a majú status `pending` — schválený,
//! zamietnutý aj zrušený výdavok sa neupomína. Po rebuildu knihy sa tabuľa
//! vyprázdni spolu s ostatnými dátami knihy (wipe list, `PURGE_SQL`, `COUNT_SQL` —
//! brána WI 295); replay ju **neobnoví** (nie je v op-logu) — presne rovnako
//! ako `fin_reminder_log` (`wi338_rebuild_knihy_vymaze_log`).
//!
//! # Clean-room (D-104)
//! Kód Money Manager Ex sme nečítali.

use rusqlite::{params, Connection};

use super::expenses::{policy_raw, required_approvers_for};
use super::reminder_log::{message_hash, CODE_REMINDER_CHANNEL_INVALID};
use super::reminders::{date_days, CODE_REMINDER_DATE_INVALID};

// --- migrácia V28 -----------------------------------------------------------

/// **Migrácia V28 (WI 536, D-100 OK #6507 možnosť B):** append-only tabuľa
/// `fin_expense_reminder_log`. Slot 28 podľa D-62 (V27 patrí WI 532 a je v
/// základni skôr; pri rebase prečíslovať per D-62 — číslo určuje merge).
/// Rebrík `V1..=V28` súvislý drží stráž `d62_finance_ladder_matches_schema_version`.
///
/// DDL zrkadlí `reminder_log::MIGRATION_V21` stĺpec po stĺpci (rovnaký
/// predmet upomínania, iný typ objektu): `generated_on` (nie `sent_on`),
/// `sent_on` nullable a **nikdy tu nezapisovaný**, a **jediný** constraint je
/// `PRIMARY KEY (book_id, expense_id, generated_on, channel)`. Žiadne
/// `CHECK`, žiadny FK: `INSERT OR IGNORE` by ticho prehltol aj ich chybu
/// (G2, rovnaká abeceda ako vo V21). Index
/// `fin_expense_reminder_log_lookup` nie je constraint — je to vyhľadávací
/// index na dotaz „posledná upomienka tohto výdavku v tomto kanáli",
/// zrkadlí `fin_reminder_log_lookup`.
///
/// **Nemení definíciu súčtu** — tabuľa nie je vo feede (nie je v op-logu),
/// preto `FIN_PROJECTION_VERSION` **nerastie** (20 ostáva; presne ten istý
/// argument ako pri V21/`fin_reminder_log`).
pub const MIGRATION_V28: &str = "
CREATE TABLE fin_expense_reminder_log (book_id TEXT NOT NULL, expense_id TEXT NOT NULL,
  generated_on TEXT NOT NULL, channel TEXT NOT NULL, message_hash TEXT NOT NULL,
  sent_on TEXT, created_at INTEGER NOT NULL,
  PRIMARY KEY (book_id, expense_id, generated_on, channel)) STRICT;
CREATE INDEX fin_expense_reminder_log_lookup ON fin_expense_reminder_log (book_id, expense_id, channel, generated_on);
";

/// **Down** k V28 — neregistrovaný v `migrations()` (rebrík je dopredu,
/// D-62); operačný návrat, ktorý test `wi536_up_down_na_naplnej_db` meria,
/// že down tabuľku aj index naozaj zoberie. Rovnaký vzor ako
/// `expense_attachments::MIGRATION_V27_DOWN`.
pub const MIGRATION_V28_DOWN: &str = "
DROP INDEX IF EXISTS fin_expense_reminder_log_lookup;
DROP TABLE IF EXISTS fin_expense_reminder_log;
";

// --- menovité kódy (D-64) ---------------------------------------------------

/// Zlyhanie zápisu do `fin_expense_reminder_log`. `INSERT OR IGNORE`
/// **nesmie** znamenať „každá chyba je jedno": rusqlite vráti chybu, ak SQL
/// zlyhá na niečom inom než na kľúči (napr. STRICT typ), a to je hlasná
/// chyba. Rovnaký kódový vzor ako `reminder_log::CODE_REMINDER_LOG_WRITE_FAILED`.
pub const CODE_EXPENSE_REMINDER_LOG_WRITE_FAILED: &str = "expense_reminder_log_write_failed";
/// `changes()` vrátil hodnotu mimo {0, 1} — jeden `INSERT OR IGNORE` nemôže
/// zmeniť viac než jeden riadok (G2: hlasná chyba, nie tichá interpretácia).
pub const CODE_EXPENSE_REMINDER_LOG_CHANGES_INVALID: &str =
    "expense_reminder_log_changes_invalid";
/// Zlyhanie dotazu na čakajúce výdavky (príprava behu) — hlasný kód, nie
/// tichá dvadsať s prázdnymi košmi (rovnaký vzor ako
/// `reminder_query_failed` vo WI 274).
pub const CODE_EXPENSE_REMINDER_QUERY_FAILED: &str = "expense_reminder_query_failed";
/// **Per-položková stráž meny (D-64):** výdavok bez meny v riadku
/// (`currency = ''`) nedá zostaviť text upomienky s jednotkou sumy
/// (D-127: reťazec sumy nesmie byť bez meny). Cesta RESTom sem taký riadok
/// nedostane (`expense_currency_mismatch` pri create), ale doména radšej
/// hlasá „neviem" než fabrikuje text bez jednotky — presne ten istý typ
/// per-položkovej stráže, aký má fakturačný beh pri `due_date`
/// (`reminder_date_invalid`). Chyba **jednej** položky nezruší zvyšok behu.
pub const CODE_EXPENSE_REMINDER_CURRENCY_INVALID: &str = "expense_reminder_currency_invalid";

// --- text upomienky (čistý formatter, bez e-mailov) -------------------------

/// Subject + text upomienky čakajúceho výdavku. Čistá štruktúra (rovnaký
/// vzor ako `reminders::ReminderMessage`): žiadny vedľajší efekt, žiadny
/// kontakt — **žiadna e-mailová adresa ani iný adresár** (AC4). Suma je
/// **celé číslo minor units**, nikdy f64 (D-35); menovitá mena dáva
/// reťazcu sumy jednotku (D-127).
pub fn build_expense_reminder_text(
    expense_id: &str,
    amount_minor: i64,
    currency: &str,
    required_approvers: i64,
) -> (String, String) {
    let subject = format!("Čaká na schválenie: výdavok {expense_id}");
    let text = format!(
        "Výdavok {expense_id} v sume {amount_minor} minor units {currency} čaká na \
         schválenie — política knihy vyžaduje {required_approvers} schválení. \
         Prosím, schvaľte alebo zamietnite výdavok."
    );
    (subject, text)
}

// --- kandidáti: čakajúce výdavky (brána politiky D-37) ----------------------

/// Jeden čakajúci výdavok, ktorého suma treba vyhodnotiť. Suma a mena sú
/// **z riadka výdavku** (`fin_expense`), nie z nastavenia — D-37: run si
/// počíta s primárnym zdrojom, nastavenie určuje len prah a počet
/// schvaľovateľov.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingExpense {
    pub expense_id: String,
    /// Suma v i64 minor units (D-35), presne tak, ako ju má riadok výdavku.
    pub amount_minor: i64,
    pub currency: String,
}

/// Čakajúce výdavky knihy: `status = 'pending'` a nie v koši
/// (`trashed_on IS NULL`, D-09). **Bez** filtrovania sumy — gate
/// „vyžaduje schválenie" počíta [`required_approvers_for`] per položka
/// ([`run_for_day`]), nie druhá kópia pravidla v SQL (D-37).
///
/// Poradie `(created_at, expense_id)` je deterministické (D-35): report behu
/// je opakovateľný, dva behy v ten istý deň vidia tie isté položky v rovnakom
/// poradí.
pub fn pending_approval_expenses(
    conn: &Connection,
    book_id: &str,
) -> Result<Vec<PendingExpense>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT expense_id, amount_minor, currency
               FROM fin_expense
              WHERE book_id = ?1 AND status = 'pending' AND trashed_on IS NULL
              ORDER BY created_at, expense_id",
        )
        .map_err(|e| {
            tracing::warn!(error = %e, book_id, "upomienky výdavkov: dotaz na čakajúce výdavky zlyhal");
            format!("{CODE_EXPENSE_REMINDER_QUERY_FAILED}: dotaz na čakajúce výdavky zlyhal")
        })?;
    let rows = stmt
        .query_map(params![book_id], |r| {
            Ok(PendingExpense {
                expense_id: r.get(0)?,
                amount_minor: r.get(1)?,
                currency: r.get(2)?,
            })
        })
        .map_err(|e| {
            tracing::warn!(error = %e, book_id, "upomienky výdavkov: čítanie čakajúcich výdavkov zlyhalo");
            format!("{CODE_EXPENSE_REMINDER_QUERY_FAILED}: čítanie čakajúcich výdavkov zlyhalo")
        })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{CODE_EXPENSE_REMINDER_QUERY_FAILED}: {e}"))
}

// --- zápis: INSERT OR IGNORE + changes() ------------------------------------

/// Zapíše jeden riadok upomienky výdavku a **líši vložený od ignorovaného**
/// cez `changes()` — presne ten istý vzor ako [`super::reminder_log::record_reminder`]
/// (G2): `1` = vložené, `0` = kľúč už existoval (druhý beh v ten istý deň,
/// alebo preteky dvoch behov). Hodnota mimo `{0, 1}` je hlasná
/// [`CODE_EXPENSE_REMINDER_LOG_CHANGES_INVALID`]. `sent_on` sa **píše ako
/// NULL** — odosielanie neexistuje (logika M2 #4201, dedená WI 338).
pub fn record_expense_reminder(
    conn: &Connection,
    book_id: &str,
    expense_id: &str,
    generated_on: &str,
    channel: &str,
    hash: &str,
    created_at: i64,
) -> Result<bool, String> {
    let changed = conn
        .execute(
            "INSERT OR IGNORE INTO fin_expense_reminder_log \
             (book_id, expense_id, generated_on, channel, message_hash, sent_on, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
            params![book_id, expense_id, generated_on, channel, hash, created_at],
        )
        .map_err(|e| {
            // Surová veta rusqlite patrí do logu uzla, nie na drôt (D-127,
            // pozn. 1 verdiktu #4456 — rovnaká úprava ako vo WI 344 follow-up).
            tracing::warn!(
                error = %e,
                book_id,
                expense_id,
                generated_on,
                channel,
                "upomienky výdavkov: zápis do logu upomienok zlyhal (kľúčová kolízia to nie je, \
                 INSERT OR IGNORE ju prehltne bez chyby)"
            );
            format!(
                "{CODE_EXPENSE_REMINDER_LOG_WRITE_FAILED}: zápis upomienky do logu zlyhal"
            )
        })?;
    if changed > 1 {
        tracing::warn!(
            changes = changed,
            book_id,
            expense_id,
            generated_on,
            channel,
            "upomienky výdavkov: zápis vrátil neočakávaný počet zmien"
        );
        return Err(format!(
            "{CODE_EXPENSE_REMINDER_LOG_CHANGES_INVALID}: zápis upomienky nevrátil očakávaný \
             počet zmien"
        ));
    }
    tracing::info!(
        book_id = %book_id,
        expense_id = %expense_id,
        generated_on = %generated_on,
        channel = %channel,
        outcome = if changed == 1 { "vlozeny" } else { "ignorovany" },
        "fin_expense_reminder_log (WI 536)"
    );
    Ok(changed == 1)
}

// --- beh pre jeden deň (WI 536) ---------------------------------------------

/// Jeden výsledok behu: upomienka čakajúceho výdavku a tvrdenie, či riadok
/// skutočne vznikol. Tvar zrkadlí [`super::reminder_log::ReminderOutcome`] —
/// `number` tu nie je (výdavok nemá číslo dokladu), `amount_minor` je **z
/// riadka výdavku** (nie zostatok: výdavok sa nehradí nohami, D-37).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpenseReminderOutcome {
    pub expense_id: String,
    /// Referenčný deň, ku ktorému upomienka vznikla (= `today` parametra).
    pub generated_on: String,
    pub channel: String,
    pub message_hash: String,
    /// Suma výdavku v i64 minor units (**z riadka výdavku**). REST ju vydáva
    /// ako **reťazec** (D-68), nikdy JSON číslo (D-35).
    pub amount_minor: i64,
    /// Menovitý kód meny (D-127), aby reťazec sumy nebol bez jednotky.
    pub currency: String,
    /// `true` = riadok vložený, `false` = kľúč už existoval (ignorovaný).
    pub inserted: bool,
}

/// Výsledok **behu** nad celou knihou pre jeden referenčný deň — presne ten
/// istý trojkošový tvar ako [`super::reminder_log::ReminderRun`]: jedna
/// zlá položka **nezruší ostatné** (chyba sa zapíše do `errors` a beh
/// pokračuje). Chyba *prípravy* (politika knihy, dotaz na výdavky) je hlasný
/// `Err` celého behu — bez nej nevieme o žiadnom výdavku nič.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExpenseReminderRun {
    /// Riadok **vznikol** (`changes() == 1`).
    pub generated: Vec<ExpenseReminderOutcome>,
    /// Riadok **už existoval** (`INSERT OR IGNORE` hlásilo `changes() == 0`
    /// — druhý beh v ten istý deň alebo preteky).
    pub already_present: Vec<ExpenseReminderOutcome>,
    /// `(expense_id, error)` — zlyhanie **jednej** položky, ktoré nezrušilo
    /// zvyšok behu. Text chyby je doménová veta s menovitým kódom (D-64).
    pub errors: Vec<(String, String)>,
}

/// **Beh** — to, čo volá `POST …/expense-reminders/run`. Postupnosť krokov
/// nie je výzdoba:
/// 1. stráž kanála (prázdny kanál by mal kľúč, ktorý nerozlišuje, kam
///    upomienka patrí — hlasný [`CODE_REMINDER_CHANNEL_INVALID`], **ten istý
///    kód** ako pri fakturačnom behu: tá istá odmietnutá chyba má jedno meno,
///    D-37/D-64),
/// 2. referenčný deň ako ISO dátum (hlasný [`CODE_REMINDER_DATE_INVALID`];
///    `date_days` je tá istá kalendárna aritmetika ako vo WI 274/530, D-37),
/// 3. politika knihy `expenses::policy_raw` (hlasný `expense_policy_invalid`
///    — príprava behu; **žiadne druhé pravidlo**, D-37),
/// 4. kandidáti [`pending_approval_expenses`] (pending, nie v koši),
/// 5. per položka: gate `amount > required_over` (tá istá podmienka ako
///    vnútri [`required_approvers_for`], D-37), počet schvaľovateľov do
///    textu počíta [`required_approvers_for`], text
///    [`build_expense_reminder_text`], hash [`reminder_log::message_hash`]
///    (ten istý hashovač ako faktúry, D-37), zápis
///    [`record_expense_reminder`].
///
/// Dva behy v ten istý deň: rozhoduje `INSERT OR IGNORE` — druhý beh nahlási
/// existujúci riadok v `already_present` (`changes() == 0`), aj keby prebehol
/// súbežne (PK + IGNORE rozhodujú, nie predkontrolný SELECT).
pub fn run_for_day(
    conn: &Connection,
    book_id: &str,
    today: &str,
    channel: &str,
    created_at: i64,
) -> Result<ExpenseReminderRun, String> {
    if channel.trim().is_empty() {
        return Err(format!(
            "{CODE_REMINDER_CHANNEL_INVALID}: kanál '{channel}' je prázdny — riadok \
             bez kanála by mal kľúč, ktorý nerozlišuje, kam upomienka patrí (D-64)"
        ));
    }
    if date_days(today).is_none() {
        return Err(format!(
            "{CODE_REMINDER_DATE_INVALID}: 'today' '{today}' nie je ISO YYYY-MM-DD"
        ));
    }
    // Politika a kandidáti sú príprava behu: ich chyba je hlasný Err celého
    // behu (tichá dvadsať s prázdnymi košmi by tvrdila, že kniha nemá čo
    // upomínať — presne ten istý argument ako `reminder_log::run_for_day`).
    let policy = policy_raw(conn, book_id)?;
    let candidates = pending_approval_expenses(conn, book_id)?;
    let mut run = ExpenseReminderRun::default();
    for exp in candidates {
        // Gate D-37: **tá istá strictly-greater podmienka**, akou vnútri
        // `required_approvers_for` rozhoduje, či „výdavok patrí do režimu
        // `required_approvers` schválení" — upomienka platí presne pre
        // výdavky nad prahom (AC2: „sumy nad politikou
        // `expense_approval.required_over`"). Nie je to druhé pravidlo: je
        // to isté porovnanie (`amount > required_over`) a tá istá
        // konvencia hranice (dedičstvo WI 264 — vydavok presne na prahu
        // prah „neprekročil"). Počet schvaľovateľov do textu počíta
        // [`required_approvers_for`] (ten istý zdroj ako schvaľovacia
        // fronta, WI 402 default 1).
        if exp.amount_minor <= policy.required_over {
            continue;
        }
        let required = required_approvers_for(exp.amount_minor, policy);
        match record_one(conn, book_id, &exp, required, today, channel, created_at) {
            Ok(o) => {
                if o.inserted {
                    run.generated.push(o);
                } else {
                    run.already_present.push(o);
                }
            }
            Err(e) => run.errors.push((exp.expense_id.clone(), e)),
        }
    }
    Ok(run)
}

/// Kroky 5 nad jednou položkou — jediné miesto, kde sa pre položku rozhoduje
/// a zapisuje (D-37). Chyba sa vracia **hore do koša `errors`**, kde nezruší
/// zvyšok behu.
fn record_one(
    conn: &Connection,
    book_id: &str,
    exp: &PendingExpense,
    required_approvers: i64,
    today: &str,
    channel: &str,
    created_at: i64,
) -> Result<ExpenseReminderOutcome, String> {
    // Per-položková stráž meny (D-64): text bez jednotky sumy by klamal,
    // koľko sa žiada schváliť.
    if exp.currency.trim().is_empty() {
        return Err(format!(
            "{CODE_EXPENSE_REMINDER_CURRENCY_INVALID}: výdavok {} nemá menu — text upomienky \
             by niesol sumu bez jednotky (D-64/D-127)",
            exp.expense_id
        ));
    }
    let (subject, text) = build_expense_reminder_text(
        &exp.expense_id,
        exp.amount_minor,
        &exp.currency,
        required_approvers,
    );
    // Ten istý deterministický hashovač ako fakturačné upomienky (D-37:
    // druhá kópia hashu by sa raz rozšla).
    let hash = message_hash(&subject, &text);
    let inserted = record_expense_reminder(
        conn,
        book_id,
        &exp.expense_id,
        today,
        channel,
        &hash,
        created_at,
    )?;
    Ok(ExpenseReminderOutcome {
        expense_id: exp.expense_id.clone(),
        generated_on: today.to_string(),
        channel: channel.to_string(),
        message_hash: hash,
        amount_minor: exp.amount_minor,
        currency: exp.currency.clone(),
        inserted,
    })
}