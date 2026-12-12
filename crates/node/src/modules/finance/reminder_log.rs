//! **WI 338 (F20.7 G2a, D-178):** **stav** upomienok — append-only tabuľa
//! `fin_reminder_log` a doménová funkcia „vyhodnoť a zapíš".
//!
//! # Prečo táto karta vôbec existuje (D-178)
//! WI 274 postavila **výpočet** upomienok ([`overdue_invoices`],
//! [`reminder_due`], [`build_reminder`]) a nič ho neukladal. Bez zápisu sa
//! `reminder_due` pýta na `last_reminder`, ktorému nikto nedá odpoveď:
//! prvá upomienka je vždy „prvá" a dvakrát v ten istý deň nikto nezakáže.
//! Táto karta pridáva **chýbajúcu odpoveď**, nie druhý výpočet — pravidlá
//! dní, prah z `fin_setting`, kôš aj zostatok naďalej počítá `reminders`
//! a `payment_pairing` (D-37: jeden zdroj pravdy, druhá kópia je zakázaná).
//!
//! # mimo logu operácií (akceptačné kritérium karty)
//! Riadok **nevzniká operáciou**: žiadna nová položka `OP_TYPES` (48),
//! žiadny `apply_op`, žiadny `fin_applied_op` marker. `records` (jadrový
//! log) sa pri zápise nepohne — meria to stráž
//! `wi338_notifikacni_konzumenti_su_nulovi_a_pin_reminder_logu`. Tabuľa
//! preto **nie je vo feede súčtu** ([`checksum_feed`] neexistuje) a
//! `FIN_PROJECTION_VERSION` **nerastie** (15): súčet knihy je definícia
//! toho, čo log obsahuje, a riadok mimo logu do nej patríť nemôže. Test
//! `wi338_sucet_knihy_sa_po_zapise_nezmeni` to meria — nie je to dekorácia,
//! negatívna kontrola (pridanie feedu) ho zčervenie. **WI 495:** tabuľa nie
//! je ani v záloze finbak (D-35) — archív aj odpoveď obnovy teraz nesú
//! aditívne pole `out_of_log_excluded` (`finance_backup.rs`), takže o jej
//! neprítomnosti po obnove informuje klient, nie mlčanie.
//!
//! # `generated_on`, nie `sent_on` — písomné OK M2 #4201, voľba (b)
//! Karta tabuľu menuje s `sent_on`. **Odosielanie ani REST ruta v tejto
//! karte nie sú** (G2b), takže riadok vzniká pri **generovaní** a stĺpec
//! by menom tvrdil niečo, čo sa nestalo. M2 preto výslovne uložil pomenovať
//! stĺpec `generated_on` a `sent_on` **nechať neobsadený** pre G2b:
//! - `generated_on` = referenčný deň, ku ktorému sa upomienka vyhodnotila
//!   (a kedy vznikol jej text). Je to **hodnota, ktorú poznáme a ktorá je
//!   pravdivá už dnes**.
//! - `sent_on` = `NULL`. `NULL` nie je klamanie: je to jediná poctivá
//!   odpoveď na „kedy to bolo odoslané", kým odosielanie neexistuje.
//!   G2b ho zapíše bez ďalšej migrácie.
//! - unikátny kľúč je `(book_id, invoice_id, generated_on, channel)` —
//!   `sent_on` v ňom **nie je**, lebo v čase zápisu nemá hodnotu a kľúč
//!   s `NULL` by idempotenciu nerozhodoval.
//!
//! # Idempotencia rozhoduje INSERT, nie kontrola
//! `INSERT OR IGNORE` + `PRIMARY KEY (book_id, invoice_id, generated_on,
//! channel)`: dva behy v ten istý deň zapíšu **jeden** riadok. Kontrola
//! „existuje už?" pred INSERTom by bola preteku vzdorná (dva procesy,
//! ten istý deň) a navyše by nedokázala rozlíšiť, či riadok vznikol nám
//! alebo už tam bol. Rozhoduje teda **jediný** constraint, ktorý môže
//! reálne prasknúť, a jeho výsledok sa líši cez `changes()`:
//! `1` = vložené, `0` = ignorované. `INSERT OR IGNORE` ticho prehltne aj
//! *inú* chybu — preto táto tabuľa **nesmie mať žiadny iný dosiahnuteľný
//! constraint**: žiadne `CHECK`, žiadny cudzí kľúč, a `NOT NULL` je len na
//! stĺpcoch, ktoré väzba viaže z Rust typov (`&str` → TEXT, `i64` →
//! INTEGER v STRICT tabuli), teda nemôžu byť NULL ani zlého druhu.
//! `channel` je zámerne **voľný TEXT bez abecedy**: `ChannelKind` nepozná
//! notifikačný druh (hlavička `reminders`) a `CHECK` by bol druhý
//! dosiahnuteľný constraint, ktorý by `INSERT OR IGNORE` prehltol. Abecedu
//! definuje G2b, až bude čo posielať.
//!
//! # Doména nevidí hodiny
//! Referenčný deň je **parameter** ([`evaluate_and_record`], `today`), nie
//! `now()` vo vnútri (D-35: determinizmus; rovnaký deň, rovnaký výsledok).
//! `created_at` je tiež parameter volajúceho — doména si nepožičiava hodiny.
//!
//! # Kôš (D-36) a väzba na knihu
//! Riadky sa viažu na **knihu**, nie na živú faktúru: `book_id` je prvá
//! časť kľúča a žiadny FK na `fin_invoice` neexistuje (SQLite bez
//! `PRAGMA foreign_keys` by FK klamal — precedent `transfer_link`).
//! Náhľad logu sa preto pýta len na faktúry, ktoré **prešli bránou koša**:
//! [`last_generated_on`] sa volá výhradne nad výsledkom
//! [`overdue_invoices`], ktorý vylučuje `trashed_on IS NOT NULL` (stráž
//! `wi274_trashed_faktura_sa_neupomina`). Log tak neprežíva ako sirotek po
//! vyhodení faktúry a pri rebuilde knihy sa maže spolu s ostatnými dátami
//! knihy (`PURGE_SQL`, `COUNT_SQL`, rebuild wipe — brána WI 295).
//!
//! # Peniaze
//! Text upomienky píše **zostatok** `total − paid` z `reminders` (WI 281);
//! táto karta do sumy nezasahuje, len jej hash ukladá.
//!
//! # Clean-room (D-104)
//! Kód Money Manager Ex sme nečítali.

use rusqlite::{params, Connection};

use super::reminders::{
    build_reminder, overdue_invoices, reminder_due, reminder_setting, OverdueInvoice,
    ReminderSetting,
};

// --- migrácia V21 ----------------------------------------------------------

/// **Migrácia V21 (WI 338 / F20.7 G2a):** append-only tabuľa
/// `fin_reminder_log`. Slot 21 podľa D-62 (V20 patrÍ WI 276 a je v `main`
/// skôr; písomné OK M2 #4201 podmienka 1 — pred dokončením premerať, že
/// V21 nikto neobsadil). Rebrík `V1..=V21` súvislý drží stráž
/// `d62_finance_ladder_matches_schema_version`.
///
/// DDL v znení písomného OK M2 #4201: stĺpec `generated_on` (nie
/// `sent_on`, voľba (b) — dôvod v hlavičke modulu), `sent_on` nullable a
/// **nikdy tu nezapisovaný**, a **jediný** constraint je
/// `PRIMARY KEY (book_id, invoice_id, generated_on, channel)`. Žiadne
/// `CHECK`, žiadny FK: `INSERT OR IGNORE` by ticho prehltol aj ich chybu
/// (podmienka 6 OK). Index `fin_reminder_log_lookup` nie je constraint —
/// je to vyhľadávací index na dotaz „posledná upomienka tejto faktúry v
/// tomto kanáli", aby nebol full-scan nad append-only tabuľou.
///
/// **Nemení definíciu súčtu** — tabuľa nie je vo feede, preto
/// `FIN_PROJECTION_VERSION` **nerastie** (na rozdiel od V17/V19/V20, ktoré
/// feed pridali). Dôkaz meria `wi338_sucet_knihy_sa_po_zapise_nezmeni`.
pub const MIGRATION_V21: &str = "
CREATE TABLE fin_reminder_log (book_id TEXT NOT NULL, invoice_id TEXT NOT NULL,
  generated_on TEXT NOT NULL, channel TEXT NOT NULL, message_hash TEXT NOT NULL,
  sent_on TEXT, created_at INTEGER NOT NULL,
  PRIMARY KEY (book_id, invoice_id, generated_on, channel)) STRICT;
CREATE INDEX fin_reminder_log_lookup ON fin_reminder_log (book_id, invoice_id, channel, generated_on);
";

// --- menovité kódy ---------------------------------------------------------

/// `channel` je prázdny alebo len biele znaky — riadok bez kanála by v
/// kľúči znamenal „neviem, kam to patrÍ" a idempotencia by sa rozhodovala
/// podľa prázdneho reťazca. Hlasný kód, nie tichý default (D-64).
pub const CODE_REMINDER_CHANNEL_INVALID: &str = "reminder_channel_invalid";
/// Zlyhanie zápisu do `fin_reminder_log`. `INSERT OR IGNORE` **nesmie**
/// znamenať „každá chyba je jedno": rusqlite tu vráti chybu, ak SQL zlyhá
/// na niečom inom než na kľúči (napr. STRICT typ), a to je hlasná chyba.
pub const CODE_REMINDER_LOG_WRITE_FAILED: &str = "reminder_log_write_failed";
/// `changes()` vrátil hodnotu mimo {0, 1} — jeden `INSERT OR IGNORE` nemôže
/// zmeniť viac než jeden riadok. Ak by sa to stalo, nie je to idempotencia
/// ale iný príkaz; ticho by to znamenalo stratenú informáciu o zápise.
pub const CODE_REMINDER_LOG_CHANGES_INVALID: &str = "reminder_log_changes_invalid";

// --- abeceda kanálov (G2b, WI 344) -----------------------------------------

/// **Kanál `inbox`** — schránka uzla, ktorú číta FE. G2a nechala stĺpec
/// `channel` ako voľný TEXT **bez abecedy** zámerne: vtedy nebolo čo
/// posielať a `CHECK` by bol druhý dosiahnuteľný constraint, ktorý by
/// `INSERT OR IGNORE` ticho prehltol (hlavička modulu). G2b tu je a karta
/// menuje FE schránku, preto abecedu definuje **toto** miesto — jediné,
/// ktoré stĺpec vlastní (D-37).
pub const CHANNEL_INBOX: &str = "inbox";
/// Uzatvorená množica kanálov, ktoré dnes uzol pozná. E-mail ani iný
/// dopravca tu nie je, lebo uzol notifikačný systém nemá (hlavička
/// `reminders`) a log nesmie tvrdiť kanál, ktorý nik nepoužije.
pub const CHANNELS: &[&str] = &[CHANNEL_INBOX];

/// `true` = kanál je v abecede. Prázdny reťazec nie je kanál (doménová
/// stráž [`CODE_REMINDER_CHANNEL_INVALID`] ho odmieta aj pri priamom volaní).
pub fn is_known_channel(channel: &str) -> bool {
    CHANNELS.contains(&channel)
}

// --- hash textu upomienky --------------------------------------------------

/// Deterministický odtlačok textu upomienky (blake3, hex 64 znakov).
/// Ukladáme **hash**, nie text: karta definuje stĺpec `message_hash` a
/// duplikát textu v projekcii by bol druhá kópia toho, čo už generuje
/// `build_reminder`. Hash je deterministický (D-35): rovnaké pole,
/// rovnaký odtlačok — preto dva behy v ten istý deň dajú ten istý riadok.
pub fn message_hash(subject: &str, text: &str) -> String {
    let mut h = blake3::Hasher::new();
    h.update(subject.as_bytes());
    // oddelovač: bez neho by `("a", "bc")` a `("ab", "c")` dali ten istý
    // odtlačok, čo by bolo tichá kolízia dvoch rôznych upomienok.
    h.update(b"\n");
    h.update(text.as_bytes());
    h.finalize().to_hex().to_string()
}

// --- čítanie stavu: posledná upomienka faktúry v kanáli --------------------

/// Posledný deň, ku ktorému bola faktúre vygenerovaná upomienka v danom
/// kanáli, teda hodnota pre `last_reminder` parameter [`reminder_due`].
///
/// `MAX(generated_on)` nad `TEXT` ISO `YYYY-MM-DD` je chronologické maximum
/// (pevná šírka, lexikografické poradie = chronologické — rovnaký predpoklad
/// ako všade inde v moduli, pozri `is_iso_date`).
///
/// Dotaz sa **neviaže na `fin_invoice`**: volá sa len nad faktúrami, ktoré
/// už prešli bránou koša v [`overdue_invoices`] (podmienka 8 OK M2 #4201).
pub fn last_generated_on(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
    channel: &str,
) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT MAX(generated_on) FROM fin_reminder_log \
         WHERE book_id = ?1 AND invoice_id = ?2 AND channel = ?3",
        params![book_id, invoice_id, channel],
        |r| r.get::<_, Option<String>>(0),
    )
    .map_err(|e| {
        // **WI 344 follow-up (D-127, pozn. 1 verdiktu #4456):** surová veta
        // rusqlite (`no such table: fin_reminder_log`) patrí do logu uzla,
        // nie do teľa odpovede. Na drôt ide doménová veta s menovitým kódom —
        // bez mena tabule, takže `reject_detail` na hranici drôtu nemá čo
        // upratovať a poistka zostáva len poistkou.
        tracing::warn!(
            error = %e,
            book_id,
            invoice_id,
            channel,
            "upomienky: zistenie poslednej upomienky zlyhalo"
        );
        format!("{CODE_REMINDER_LOG_WRITE_FAILED}: zistenie poslednej upomienky zlyhalo")
    })
}

// --- zápis: INSERT OR IGNORE + changes() -----------------------------------

/// Zapíše jeden riadok upomienky a **líši vložený od ignorovaného** cez
/// `changes()` (podmienka 6 OK M2 #4201). Návratová hodnota je pravdivé
/// tvrdenie o tom, čo sa stalo — nie tichá dvadsať:
/// - `true` = riadok **vložený** (`changes() == 1`),
/// - `false` = riadok **ignorovaný**, kľúč už existoval (`changes() == 0`).
///
/// `rusqlite::Connection::execute` vracia práve `sqlite3_changes()`, teda
/// číslo, ktoré rozhoduje; hodnota mimo `{0, 1}` je hlasná
/// [`CODE_REMINDER_LOG_CHANGES_INVALID`], nikdy nie tichá interpretácia.
/// `sent_on` sa **píše ako NULL** — odosielanie neexistuje (voľba (b)).
pub fn record_reminder(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
    generated_on: &str,
    channel: &str,
    hash: &str,
    created_at: i64,
) -> Result<bool, String> {
    let changed = conn
        .execute(
            "INSERT OR IGNORE INTO fin_reminder_log \
             (book_id, invoice_id, generated_on, channel, message_hash, sent_on, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
            params![book_id, invoice_id, generated_on, channel, hash, created_at],
        )
        .map_err(|e| {
            // **WI 344 follow-up (D-127, pozn. 1 verdiktu #4456):** táto veta
            // bola na drôtu s menom tabule aj s menom SQL príkazu. Interné
            // mená patria do logu uzla; klient potrebuje vedieť len to, že
            // zápis upomienky zlyhal a že ide o doménovú chybu s kódom.
            tracing::warn!(
                error = %e,
                book_id,
                invoice_id,
                generated_on,
                channel,
                "upomienky: zápis do logu upomienok zlyhal (kľúčová kolízia to nie je, \
                 INSERT OR IGNORE ju prehltne bez chyby)"
            );
            format!("{CODE_REMINDER_LOG_WRITE_FAILED}: zápis upomienky do logu zlyhal")
        })?;
    if changed > 1 {
        // Rovnaké pravidlo ako vyššie: číslo je rusqlite detail, ide do logu.
        tracing::warn!(
            changes = changed,
            book_id,
            invoice_id,
            generated_on,
            channel,
            "upomienky: zápis vrátil neočakávaný počet zmien"
        );
        return Err(format!(
            "{CODE_REMINDER_LOG_CHANGES_INVALID}: zápis upomienky nevrátil očakávaný počet zmien"
        ));
    }
    // Rozlíšenie ide do logu uzla, nie do logu operácií (tabuľa je mimo
    // neho): bez neho by „druhý beh" vyzeral presne ako prvý.
    tracing::info!(
        book_id = %book_id,
        invoice_id = %invoice_id,
        generated_on = %generated_on,
        channel = %channel,
        outcome = if changed == 1 { "vlozeny" } else { "ignorovany" },
        "fin_reminder_log (WI 338)"
    );
    Ok(changed == 1)
}

// --- vyhodnoť a zapíš ------------------------------------------------------

/// Jeden výsledok behu „vyhodnoť a zapíš": upomienka, o ktorej doména
/// rozhodla, že patrí napísať, a tvrdenie, či riadok skutočne vznikol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderOutcome {
    pub invoice_id: String,
    pub number: String,
    /// Referenčný deň, ku ktorému upomienka vznikla (= `today` parametra).
    pub generated_on: String,
    pub channel: String,
    pub message_hash: String,
    /// **Zostatok dlhu** v i64 minor units (WI 281), nie hrubá suma —
    /// presne to číslo, ktoré píše text upomienky. REST ho vydáva ako
    /// **reťazec** (D-68), nikdy JSON číslo (D-35).
    pub remaining_minor: i64,
    /// Menovitý kód meny (D-127), aby reťazec sumy nebol bez jednotky.
    pub currency: String,
    /// `true` = riadok vložený, `false` = kľúč už existoval (ignorovaný).
    pub inserted: bool,
}

/// **Vyhodnoť a zapíš** — doménová funkcia karty. `today` je referenčný
/// deň ako **parameter** (doména nevidí hodiny), `channel` je kanál,
/// `created_at` dodáva volajúci.
///
/// Poradie krokov nie je výzdoba, je to poriadok pravdy:
/// 1. prah a opakovanie číta [`reminder_setting`] (hlasný
///    `reminder_days_invalid`, žiadny tichý default na smeti),
/// 2. [`overdue_invoices`] vyberie pohľadávky **nad prah**, živé (brána
///    koša, D-36) a **nezaplatené** — s `remaining_minor` zostatkom (WI
///    281). Práve tento zoznam je brána, mimo nej sa log nepýta (podmienka
///    8 OK M2 #4201),
/// 3. [`last_generated_on`] dá `last_reminder` z logu a [`reminder_due`]
///    rozhodne o opakovaní (ten istý deň nikdy, inak interval),
/// 4. [`build_reminder`] je tá istá funkcia textu ako vo WI 274 —
///    generujeme tou istou cestou, akou sa text ukazuje,
/// 5. [`record_reminder`] zapíše a **nahlási** vložené vs. ignorované.
///
/// Dva behy v ten istý deň: druhý už v kroku 3 neprejde (`last == today`),
/// a keby prešiel (dva procesy naraz), v kroku 5 rozhodne `INSERT OR
/// IGNORE` — duplikát nevznikne ani raz, ani pod pretekom.
pub fn evaluate_and_record(
    conn: &Connection,
    book_id: &str,
    today: &str,
    channel: &str,
    created_at: i64,
) -> Result<Vec<ReminderOutcome>, String> {
    let ctx = RunContext { today, channel, created_at };
    let (setting, found) = candidates(conn, book_id, ctx)?;
    let mut out: Vec<ReminderOutcome> = Vec::new();
    for inv in found {
        // `false` = správanie WI 338: faktúra, ktorá nie je na rade, sa v
        // výsledkoch neobjaví (druhý beh v ten istý deň vráti prázdny vektor).
        if let Some(o) = record_one(conn, book_id, &inv, &setting, ctx, false)? {
            out.push(o);
        }
    }
    Ok(out)
}

/// Parametre, ktoré platia pre **celý beh** jedného dňa. Nie sú dekorácia:
/// bez nich by `record_one` niesol osem argumentov a clippy z toho menuje
/// skutočný problém — pevné hodnoty behu sa prenášajú kus po kuse a raz sa
/// jeden zabudne. Dva vstupeň (`evaluate_and_record`, `run_for_day`) stavajú
/// ten istý kontext, takže sa nemôžu rozísť v tom, aký deň práve beží.
#[derive(Debug, Clone, Copy)]
pub struct RunContext<'a> {
    pub today: &'a str,
    pub channel: &'a str,
    pub created_at: i64,
}

/// **Kroky 1–2** — stráž kanála, prah a opakovanie, zoznam pohľadávok.
///
/// Jediné miesto, kde sa otvára nastavenie a dotaz na pohľadávky:
/// [`evaluate_and_record`] aj [`run_for_day`] začínajú tu (D-37, druhá kópia
/// pravidiel je zakázaná).
fn candidates(
    conn: &Connection,
    book_id: &str,
    ctx: RunContext<'_>,
) -> Result<(ReminderSetting, Vec<OverdueInvoice>), String> {
    if ctx.channel.trim().is_empty() {
        return Err(format!(
            "{CODE_REMINDER_CHANNEL_INVALID}: kanál '{}' je prázdny — riadok bez kanála \
             by mal kľúč, ktorý nerozlišuje, kam upomienka patrí (D-64)",
            ctx.channel
        ));
    }
    let setting = reminder_setting(conn, book_id)?;
    let found = overdue_invoices(conn, book_id, ctx.today, setting.overdue_days)?;
    Ok((setting, found))
}

/// **Kroky 3–5 nad jednou faktúrou** — jediné miesto, kde sa rozhoduje a
/// zapisuje (D-37). `Ok(None)` = faktúra ešte nie je na rade a report o nej
/// nič nevie tvrdiť.
///
/// `already_today_as_outcome` je jediná vec, v ktorej sa dva vstupeň líšia:
/// - `false` (WI 338) — riadok pre dnešný deň znamená „nie je na rade" a
///   faktúra v výsledkoch nie je; presné správanie G2a,
/// - `true` (WI 344, beh) — riadok pre dnešný deň sa nahlási s
///   `inserted == false`, lebo report musí odlíšiť **„už existuje"** od
///   **„nič k upomínaniu"**. Rozhoduje stále `INSERT OR IGNORE` a
///   `changes()`, nie kontrola pred zápisom — teda aj pod pretekom.
fn record_one(
    conn: &Connection,
    book_id: &str,
    inv: &OverdueInvoice,
    setting: &ReminderSetting,
    ctx: RunContext<'_>,
    already_today_as_outcome: bool,
) -> Result<Option<ReminderOutcome>, String> {
    let last = last_generated_on(conn, book_id, &inv.invoice_id, ctx.channel)?;
    let already_today = last.as_deref() == Some(ctx.today);
    let due =
        reminder_due(last.as_deref(), setting.repeat_days, ctx.today).map_err(|e| e.message)?;
    if !due && !(already_today_as_outcome && already_today) {
        return Ok(None);
    }
    // Text stavia WI 274 a suma je ZOSTATOK (WI 281) — nie druhá kópia.
    let msg = build_reminder(&inv.number, inv.remaining_minor, &inv.currency, inv.days_overdue)
        .map_err(|e| e.message)?;
    let hash = message_hash(&msg.subject, &msg.text);
    let inserted = record_reminder(
        conn,
        book_id,
        &inv.invoice_id,
        ctx.today,
        ctx.channel,
        &hash,
        ctx.created_at,
    )?;
    Ok(Some(ReminderOutcome {
        invoice_id: inv.invoice_id.clone(),
        number: inv.number.clone(),
        generated_on: ctx.today.to_string(),
        channel: ctx.channel.to_string(),
        message_hash: hash,
        remaining_minor: inv.remaining_minor,
        currency: inv.currency.clone(),
        inserted,
    }))
}

// --- beh pre jeden deň (WI 344, G2b) ---------------------------------------

/// Výsledok **behu** nad celou knihou pre jeden referenčný deň. Tri koše,
/// lebo karta rozlišuje vytvorené / už existujúce / chyby a jedna zlá
/// faktúra nesmie zrušiť ostatné.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReminderRun {
    /// Riadok **vznikol** (`changes() == 1`).
    pub generated: Vec<ReminderOutcome>,
    /// Riadok **už existoval** — buď pre dnešný deň, alebo pod pretekom
    /// (`INSERT OR IGNORE` hlásilo `changes() == 0`).
    pub already_present: Vec<ReminderOutcome>,
    /// `(invoice_id, number, error)` — zlyhanie **jednej** faktúry, ktoré
    /// nezrušilo zvyšok behu. Text chyby je doménová veta s menovitým kódom.
    pub errors: Vec<(String, String, String)>,
}

/// **Beh** — to, čo volá `POST …/reminders/run`. Líši sa od
/// [`evaluate_and_record`] v jedinej veci: chyba jednej faktúry sa **zbiera**
/// vedľa výsledkov a beh pokračuje (karta: čiastočné zlyhanie, HTTP 200).
/// Chyba *prípravy* (nastavenie knihy, dotaz na pohľadávky) je hlasný `Err`
/// celého behu — bez nej nevieme o žiadnej faktúre nič, a tichá dvadsať s
/// tromi prázdnymi košmi by tvrdila, že kniha nemá nič k upomínaniu.
pub fn run_for_day(
    conn: &Connection,
    book_id: &str,
    today: &str,
    channel: &str,
    created_at: i64,
) -> Result<ReminderRun, String> {
    let ctx = RunContext { today, channel, created_at };
    let (setting, found) = candidates(conn, book_id, ctx)?;
    let mut run = ReminderRun::default();
    for inv in found {
        match record_one(conn, book_id, &inv, &setting, ctx, true) {
            Ok(None) => {}
            Ok(Some(o)) => {
                if o.inserted {
                    run.generated.push(o);
                } else {
                    run.already_present.push(o);
                }
            }
            Err(e) => run.errors.push((inv.invoice_id.clone(), inv.number.clone(), e)),
        }
    }
    Ok(run)
}

// --- čítanie logu pre FE schránku (WI 344) ---------------------------------

/// Jeden riadok `fin_reminder_log` v tvare, akom patrí na drôt. Nie je to
/// dump stĺpcov (D-127): `number` dopája `LEFT JOIN` na faktúru, lebo
/// schránka bez čísla dokladu nič nevypovie, a `sent_on` je zámerne `NULL`
/// (odosielanie neexistuje, G2a to uložila ako jedinú poctivú hodnotu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderRow {
    pub invoice_id: String,
    pub number: String,
    pub generated_on: String,
    pub channel: String,
    pub message_hash: String,
    pub sent_on: Option<String>,
    pub created_at: i64,
}

/// **Zoznam** upomienok knihy, newest first, keyset stránkovanie po
/// `(generated_on, invoice_id)` — rovnaká row-value konvencia ako zoznam
/// transakcií a plánov. `before` je kurzor `(generated_on, invoice_id)`
/// posledného zobrazeného riadku; prázdny `channel` znamená „všetky kanály".
///
/// Volá sa **za** bránou `require_member` (čítanie smie akákoľvek rola) a
/// nad jedným `book_id`, takže dotaz nemá cestu k cudzím knihám.
pub fn list_reminders(
    conn: &Connection,
    book_id: &str,
    channel: &str,
    before: Option<(&str, &str)>,
    limit: i64,
) -> Result<Vec<ReminderRow>, String> {
    let (before_day, before_id) = before.unwrap_or(("", ""));
    let mut stmt = conn
        .prepare(
            "SELECT l.invoice_id, COALESCE(i.number, ''), l.generated_on, l.channel,
                    l.message_hash, l.sent_on, l.created_at
               FROM fin_reminder_log l
               LEFT JOIN fin_invoice i ON i.book_id = l.book_id AND i.invoice_id = l.invoice_id
              WHERE l.book_id = ?1
                AND (?2 = '' OR l.channel = ?2)
                AND (?3 = '' OR (l.generated_on, l.invoice_id) < (?3, ?4))
              ORDER BY l.generated_on DESC, l.invoice_id DESC
              LIMIT ?5",
        )
        .map_err(|e| format!("reminder_list_failed: {e}"))?;
    let rows = stmt
        .query_map(
            params![book_id, channel, before_day, before_id, limit],
            |r| {
                Ok(ReminderRow {
                    invoice_id: r.get(0)?,
                    number: r.get(1)?,
                    generated_on: r.get(2)?,
                    channel: r.get(3)?,
                    message_hash: r.get(4)?,
                    sent_on: r.get(5)?,
                    created_at: r.get(6)?,
                })
            },
        )
        .map_err(|e| format!("reminder_list_failed: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("reminder_list_failed: {e}"))
}
