//! **WI 270 (F20.4 rez 1) + WI 276 (F20.4 rez 2):** prepojenie faktúr
//! s platbami — doména a **write path**.
//!
//! Karta WI 270 (D-100, riaditeľ): rez 1 priniesol **len doménové typy a
//! čisté funkcie pravidiel** — žiadny `Store`, žiadny SQL, žiadna migrácia.
//! Rozhodnutie D-154: migrácia **V20 len s písomným OK M2** — to prišlo
//! rozhodnutím **#3365** (druhý manažér, WI 270; nahrádza #3362). Rez 2
//! (WI 276) preto prináša `MIGRATION_V20` + write path (op typy
//! `payment_link_create`/`payment_link_unlink`, brána, aplikácia, feed,
//! REST) presne v znení #3365: noha je **dvojica** (platba, faktúra),
//! `PRIMARY KEY (book_id, tx_id, invoice_id)` — jedna platba môže uhradiť
//! viac faktúr, faktúra prijíma čiastočné platby. Piny
//! `wi270_piny_schema_a_projicie_nehnu` boli provizórne („kým M2 nedá
//! písomné OK“) — po #3365 sú preklopené na namerané hodnoty
//! **20 / 15 / 46**.
//!
//! # Status je DERIVOVANÝ, nie uložený
//! Rovnaké rozhodnutie ako M2 pre faktúry vo WI 262 (jej bod 4: „status
//! faktúry NEULOŽÍME ako stĺpec — derivovaný z párovania“) a ako WI 264 pre
//! výdavky. [`PairingStatus`] nie je pole ani stĺpec: je to výhradne
//! funkcia [`derive_pairing_status`] nad sumou uhradených nôh a dátumom
//! splatnosti. Uložený status by bol druhá kópia tej istej skutočnosti.
//!
//! # Peniaze: i64 minor units, akumulácia v i128 (D-35)
//! Vstupy sú i64 v najmenších jednotkách, nikdy `f64`. Súčet nôh sa počíta
//! v **i128** a prekročenie i64 je hlasný kód [`CODE_AMOUNT_OVERFLOW`] —
//! i64 sčítanie by preteklo potichu. Znamienko platby je konvencia
//! `fin_transaction.amount`: príjem = kladné, výdaj = záporné
//! (`rest_dashboard.rs:173` `income = SUM(amount > 0)`,
//! `rest_projects.rs:21` `expense = SUM(amount < 0)`). Magnitúda platby je
//! `|amount|` v i128 ([`payment_magnitude_minor`]) — `|i64::MIN|` sa do i64
//! nezmestí, a preto magnitúda nikdy nie je i64.
//!
//! # Migrácia V20 — písomné OK M2 #3365 (D-154 splnené)
//!
//! ## DDL `fin_payment_link` (V20, znenie schválené #3365)
//!
//! ```text
//! CREATE TABLE fin_payment_link (
//!   book_id      TEXT NOT NULL,
//!   tx_id        TEXT NOT NULL,
//!   link_id      TEXT NOT NULL,
//!   invoice_id   TEXT NOT NULL,
//!   amount_minor INTEGER NOT NULL CHECK(amount_minor > 0),
//!   kind         TEXT NOT NULL DEFAULT 'payment' CHECK(kind IN ('payment')),
//!   created_at   INTEGER NOT NULL,
//!   created_by   TEXT NOT NULL,
//!   trashed_on   TEXT,
//!   PRIMARY KEY (book_id, tx_id, invoice_id)
//! ) STRICT;
//! CREATE UNIQUE INDEX fin_payment_link_leg_live
//!   ON fin_payment_link (book_id, link_id, tx_id) WHERE trashed_on IS NULL;
//! CREATE INDEX fin_payment_link_invoice
//!   ON fin_payment_link (book_id, invoice_id) WHERE trashed_on IS NULL;
//! ```
//!
//! - **Jeden riadok na nohu (platba, faktúra).** `PRIMARY KEY
//!   (book_id, tx_id, invoice_id)` je DB-enforced: ten istý pár nemôže byť
//!   viazaný dvakrát — ani po unlinku, lebo PK drží slot (precedent
//!   `fin_transfer_link`, V16, záväzné rozhodnutie M2 #3243) — ale jedna
//!   platba viaže **viac faktúr** a jedna faktúra prijíma **viac platieb**
//!   (čiastočné uhradenia). Doménový kód [`CODE_ALREADY_PAIRED`] a bránový
//!   [`CODE_LINK_EXISTS`] sú hlasná menovitá vrstva **pred** PK, nie
//!   náhrada za ňu: PK zachytí kolíziu aj pri priamom zápise do projekcie.
//! - `link_id` je deterministické UUIDv5 zo **zoradeného** páru
//!   `{invoice_id, tx_id}` ([`link_id`]) — idempotentný import nemôže
//!   vytvoriť druhý link k tej istej dvojici (rovnaká konštrukcia ako
//!   `transfer_link::link_id`).
//! - `trashed_on` aditívne hneď pri CREATE (D-09); unlink = unlink celého
//!   linku, `trashed_on` sadá na všetky riadky `link_id` naraz. Žiadny
//!   hard DELETE.
//! - Parciálny **unikátny** index na živých riadkoch
//!   (`fin_payment_link_leg_live`) zabraňuje, aby ten istý link obsahoval
//!   tú istú nohu dvakrát, kým je živý; kôš ju uvoľní (D-09).
//! - FK na `invoice_id` / `tx_id` stráže **brána, nie `FOREIGN KEY`**
//!   (precedent `fin_tx_split` V6 a `fin_transfer_link` V16: SQLite bez
//!   `PRAGMA foreign_keys` by klamal).
//! - `amount_minor` je **magnitúda** platby priradená faktúre (i64 minor
//!   units, D-35); znamienko ostáva na `fin_transaction.amount`
//!   (konvencia `issued`↔príjem / `received`↔výdaj, #3362). CHECK
//!   `(amount_minor > 0)` je poistka pri priamom zápise; hlasné oznámenie
//!   pred zápisom stráži bránový kód [`CODE_AMOUNT_POSITIVE`] (analógia
//!   `expense_amount_positive`).
//! - **Invarianty súčtu nie sú `CHECK`:** `SUM(amount_minor)` cez živé nohy
//!   jednej platby ≤ `|fin_transaction.amount|` a cez živé nohy jednej
//!   faktúry ≤ `fin_invoice.amount_minor` SQL `CHECK` nevie vyjadriť
//!   (agregát cez iné riadky) — stráži ich **brána pred zápisom**
//!   ([`CODE_OVERALLOCATES_TX`], [`CODE_OVERPAYS_INVOICE`]); súčty počítame
//!   v i128 a cez **živé** nohy (`trashed_on IS NULL`, D-09). Menové
//!   pravidlo (noha = mena transakcie = mena faktúry, **žiadny FX v tomto
//!   reze**) stráži [`CODE_LEG_CURRENCY_MISMATCH`].
//!
//! ## Prečo tabuľa NÔH a nie párová tabuľa
//! Presne túto opravu dostal môj predchádzajúci návrh v #3243 (M2 → WI 263):
//! párová tabuľa `(a, b)` s PK na `a` a parciálnym unikátnym indexom na `b`
//! **nestačí**, pretože noha môže byť v jednom páre `b` a v inom `a` — PK
//! kryje jeden slot, index druhý, ale sloty nie sú symetrické a riadok je
//! jeden. Tabuľa nôh dá oba sloty do **tého istého kľúčového priestoru**:
//! `PRIMARY KEY (book_id, tx_id, invoice_id)` (#3365) zakáže dvojité
//! viazanie tej istej dvojice bez ohľadu na to, v ktorom „slote“ by noha
//! mala byť.
//!
//! **Kde sa vzor prevodu neprenáša 1:1 (otvorená otázka Q1/Q3):** v
//! `fin_transfer_link` sú obe nohy páru transakcie, preto „dva riadky na
//! link“. Tu je druhou stranou **faktúra**, nie transakcia. Urobiť z
//! faktúru nohu (`tx_id = invoice_id`) by ju dalo pod PK `(book_id, tx_id)`
//! a **zakázalo čiastočné platby** — druhá platba tej istej faktúry by
//! kolidovala na riadku faktúry. Preto #3365 rozhodol: jeden riadok na
//! nohu **(platba, faktúra)**, faktúra je stĺpec `invoice_id` a kľúč je
//! `(book_id, tx_id, invoice_id)` — čiastočné platby sedia **v kľúči**,
//! nie proti nemu.
//!
//! ## Otvorené otázky pre M2
//! 1. **Vyriešené #3365:** `invoice_id` je stĺpec a noha je dvojica —
//!    PK `(book_id, tx_id, invoice_id)` DB-stráži dvojité priradenie na
//!    oboch stranách.
//! 2. **Je `vs_ref` (variabilný symbol) uložený, alebo derivovaný z
//!    poznámky transakcie?** Návrh neukladá — VS je **matchingový signál**,
//!    nie skutočnosť knihy; jeho uložením by vznikol druhý zdroj pravdy
//!    voči poznámke.
//! 3. **Čiastočné párovanie viacerými platbami:** doména už dnes sčítava
//!    uhradené nohy ([`sum_paid_minor`]) a odmieta preplatenie
//!    ([`validate_pairing`]), ale kanonický `link_id` je derivácia z
//!    **dvojice**. Pre link s N platbami sa identita musí predefinovať
//!    (zoradená N-tica?) — rozhodnutie M2. Doňho `PairingProposal.tx_ids`
//!    nesie práve jednu nohu.
//!
//! # Clean-room (D-104)
//! Kód Money Manager Ex sme nečítali.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::accounts::{is_iso_date, reject_unknown_keys, req_uuid};
use super::{format_uuid, role_allows, FinOp, ModuleOpError, ParseMode, StoreError};

// --- menovité kódy odmietnutí ----------------------------------------------

/// Faktúra a platba musia zdieľať menu (zrkadlí pravidlo dvoch nôh prevodu
/// v ich vlastnej mene).
pub const CODE_CURRENCY_MISMATCH: &str = "pairing_currency_mismatch";
/// Akumulácia súčtu prekročila i64 — počítame v i128 a hlásime to hlasne,
/// i64 by pretečiel potichu.
pub const CODE_AMOUNT_OVERFLOW: &str = "pairing_amount_overflow";
/// Súčet uhradených nôh vrátane nového návrhu presahuje sumu faktúry.
pub const CODE_OVERPAID: &str = "pairing_overpaid";
/// `issued` (pohľadávka) sa páruje len s príjmom (kladná noha),
/// `received` (záväzok) len s výdajom (záporná noha); zlé znamienko aj
/// nula (nula nemá smer) sú tento kód.
pub const CODE_KIND_DIRECTION: &str = "pairing_kind_direction";
/// `received` faktúra sa páruje len s platbou tej istej protistrany;
/// chýbajúca alebo iná protistrana je tento kód (zrkadlí
/// `invoice_counterparty_required`, invoices.rs).
pub const CODE_COUNTERPARTY_REQUIRED: &str = "pairing_counterparty_required";
/// Noha platby je už viazaná v inom linku. Doménová vrstva je hlasná
/// menovitá obrana **pred** budúcou PK `(book_id, tx_id)` — PK to isté
/// zachytí aj pri priamomápise do projekcie (návrh V20 vyššie).
pub const CODE_ALREADY_PAIRED: &str = "pairing_already_paired";
/// Dve faktúry kandidujú rovnako silno, alebo kandidát nemá žiadny
/// signál — nikdy nevyberáme silnejšiu ani krajšiu potichu
/// (pravidlo proti fabrikácii).
pub const CODE_AMBIGUOUS: &str = "pairing_ambiguous";
/// Záporný počet dní po lehote lezie do kôša `0` — záporné dni znamenajú
/// „ešte nie je po lehote“, nie „0 dní omeškanie“.
pub const CODE_AGING_NEGATIVE_DAYS: &str = "aging_negative_days";

/// Odmietnutie pravidla domény. `code` je strojovo čitateľný menovitý kód,
/// `message` začína tým istým kódom (vzor `transfer_leg_already_linked`,
/// D-64).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingError {
    pub code: &'static str,
    pub message: String,
}

// --- doménové typy ----------------------------------------------------------

/// Druh faktúry — abeceda `fin_invoice.kind` (invoices.rs:93):
/// `issued` = pohľadávka (vydaná), `received` = záväzok (prijatá,
/// povinná protistrana, CHECK invoices.rs:104).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvoiceKind {
    Issued,
    Received,
}

/// Kandidát na platbu: riadok `fin_transaction` (účet knihe, znamienko
/// podľa konvencie príjem/výdaj). `amount_minor` je **so znamienkom**
/// presne ako v projekcii; magnitúdu počíta [`payment_magnitude_minor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentCandidate {
    /// PK nohy v budúcej tabuli nôh — `(book_id, tx_id)`.
    pub tx_id: String,
    pub book_id: String,
    /// i64 minor units **so znamienkom** (D-35): kladné = príjem, záporné =
    /// výdaj (konvencia `fin_transaction.amount`).
    pub amount_minor: i64,
    pub currency: String,
    /// ISO `YYYY-MM-DD` dátum transakcie.
    pub date: String,
    /// Variabilný symbol, ak ho poznáme (z poznámky/importu). Otázka Q2
    /// návrhu: uložený, alebo derivovaný?
    pub vs_ref: Option<String>,
    /// Protistrana platby (payee); `None` = bez protistrany.
    pub counterparty_id: Option<String>,
    pub note: String,
}

/// Referencia na faktúru — projekcia `fin_invoice` (invoices.rs:90).
/// **Neobsahuje pole `status`** — status je derivácia
/// ([`derive_pairing_status`]), nie stĺpec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceRef {
    pub invoice_id: String,
    pub kind: InvoiceKind,
    pub number: String,
    /// Suma **vrátane dane** (invariant `invoice_sum_mismatch`, M1 #3237),
    /// i64 minor units.
    pub amount_minor: i64,
    pub currency: String,
    /// ISO `YYYY-MM-DD` alebo `None` = bez splatnosti.
    pub due_date: Option<String>,
    /// `received` faktúra má protistranu povinnú (DDL CHECK); `issued`
    /// môže mať `None`.
    pub counterparty_id: Option<String>,
}

/// Sila zhody faktúra↔platba. `Ambiguous` nie je „najslabší stupeň“ —
/// je to stav, kedy páru **chýba signál** alebo kandidujú dve faktúry
/// rovnako; takýto pár sa nikdy samospáruje (pravidlo proti fabrikácii).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// VS sedí na číslo faktúry **a** suma sedí presne.
    Exact,
    /// Suma sedí presne, VS nie.
    AmountOnly,
    /// VS sedí na číslo faktúry, suma nie.
    VsOnly,
    /// Žiadny signál, alebo rovnaká sila u dvoch faktúr — nerozhodnuto.
    Ambiguous,
}

/// Návrh väzby, ktorý **nikdy neaplikuje** nič sám: návrh sa perzistuje
/// len po [`UserConfirmation`] (pravidlo proti fabrikácii — stroj
/// navrhuje, človek potvrdzuje; confidence len radí UI, nikdy
/// neautorizuje zápis).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingProposal {
    /// Deterministická identita z zoradeného páru `{invoice_id, tx_id}`
    /// ([`link_id`]).
    pub link_id: String,
    pub invoice_id: String,
    /// Dnes práve jedna noha — viacnohé linky sú otvorená otázka Q3
    /// návrhu pre M2.
    pub tx_ids: Vec<String>,
    /// Magnitúda priradenej platby (i64 minor units; i64 je zaručený
    /// kontrolou [`CODE_AMOUNT_OVERFLOW`] v [`validate_pairing`]).
    pub proposed_amount_minor: i64,
    pub currency: String,
    pub confidence: Confidence,
    /// Ľudské dôvody, prečo tento návrh — čitateľné v UI, nie ozdobné.
    pub reasons: Vec<String>,
}

/// Potvrdenie návrhu človekom. Bez neho návrh zostáva návrhom;
/// zamietnutie (`accepted: false`) je platná odpoveď, nie chyba.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserConfirmation {
    pub confirmed_by: String,
    /// ISO 8601 čas rozhodnutia (perzistencia príde až s migráciou).
    pub decided_at: String,
    pub accepted: bool,
    pub note: String,
}

/// Stav úhrady faktúry. **Derivovaný, nikdy uložený** — presne
/// rozhodnutie M2 vo WI 262 (status faktúry sa neukladá ako stĺpec).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingStatus {
    /// Žiadna uhradená noha a nie je po lehote.
    Unpaired,
    /// `0 < paid_sum < total` — aj po lehote (viď [`derive_pairing_status`]).
    PartiallyPaid,
    /// `paid_sum >= total`.
    Paid,
    /// `paid_sum == 0` a `today > due_date` — len nulová úhrada.
    Overdue,
}

/// Jedna živá noha už viazaná na faktúru (čitateľný pohľad na budúcu
/// tabuľu nôh). `amount_minor` je **magnitúda** priradená faktúre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedLeg {
    pub tx_id: String,
    pub link_id: String,
    pub amount_minor: i64,
}

// --- čistá aritmetika -------------------------------------------------------

/// Magnitúda platby v **i128**: `|i64::MIN|` sa do i64 nezmestí, preto
/// magnitúda nikdy nie je i64 (D-35 — presná celočíselná aritmetika).
pub fn payment_magnitude_minor(amount_minor: i64) -> i128 {
    (amount_minor as i128).abs()
}

/// Smer platby voči druhu faktúry: `issued` (pohľadávka) sa plní **príjmom**
/// (kladná noha), `received` (záväzok) sa plní **výdajom** (záporná noha).
/// Nula nemá smer → `false` pre oba druhy (hlás [`CODE_KIND_DIRECTION`]).
pub fn payment_direction_ok(kind: InvoiceKind, amount_minor: i64) -> bool {
    match kind {
        InvoiceKind::Issued => amount_minor > 0,
        InvoiceKind::Received => amount_minor < 0,
    }
}

/// Súčet magnitúd už uhradených nôh. Akumulátor je **i128**; prekročenie
/// i64 je hlasný [`CODE_AMOUNT_OVERFLOW`] — nikdy tichý wrap.
pub fn sum_paid_minor(legs: &[PairedLeg]) -> Result<i64, PairingError> {
    let mut acc: i128 = 0;
    for leg in legs {
        acc += payment_magnitude_minor(leg.amount_minor);
        if acc > i64::MAX as i128 {
            return Err(PairingError {
                code: CODE_AMOUNT_OVERFLOW,
                message: format!(
                    "pairing_amount_overflow: súčet uhradených nôh prekročil i64 (i128 akumulátor \
                     = {acc}) — sčítanie v i64 by preteklo potichu (D-35)"
                ),
            });
        }
    }
    Ok(acc as i64)
}

// --- deterministická identita linku -----------------------------------------

/// `link_id` = deterministické UUIDv5 zo **zoradeného** páru
/// `{invoice_id, tx_id}` — rovnaká konštrukcia ako `transfer_link::link_id`
/// (#3243): idempotentný import nemôže vytvoriť druhý link k tej istej
/// dvojici; kanonika je derivácia, nie obrana proti duplicite (tú drží PK).
pub fn link_id(book_id: &str, invoice_id: &str, tx_id: &str) -> String {
    let (lo, hi) = if invoice_id <= tx_id {
        (invoice_id, tx_id)
    } else {
        (tx_id, invoice_id)
    };
    let digest = blake3::hash(format!("{book_id}\x1ffin_payment_link\x1f{lo}\x1f{hi}").as_bytes());
    let src = digest.as_bytes();
    let mut u = [0u8; 16];
    u.copy_from_slice(&src[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    format_uuid(&u)
}

// --- pravidlá väzby ----------------------------------------------------------

/// Validácia jedného páru (faktúra, platba) voči už viazaným nohám.
/// `already_paired` sú všetky živé nohy, ktoré s touto platbou/faktúrou
/// prichádzajú do styku (volá ich volajúci — doména nepozná DB).
///
/// Poradie kontrol je **úmyselné** a testované: identita (noha už viazaná)
/// → mena → smer → protistrana → sumy (overflow pred overpaid, lebo
/// aritmetický fakt je predtým, než sa porovnáva s limitom).
///
/// Kódy: [`CODE_ALREADY_PAIRED`], [`CODE_CURRENCY_MISMATCH`],
/// [`CODE_KIND_DIRECTION`], [`CODE_COUNTERPARTY_REQUIRED`],
/// [`CODE_AMOUNT_OVERFLOW`], [`CODE_OVERPAID`].
pub fn validate_pairing(
    invoice: &InvoiceRef,
    payment: &PaymentCandidate,
    already_paired: &[PairedLeg],
) -> Result<(), PairingError> {
    // 1. identita: noha nesmie byť viazaná dvakrát. Budúca PK
    //    `(book_id, tx_id)` to isté zakáže v DB (návrh V20) — toto je
    //    hlasná menovitá vrstva pred ňou, nie jej náhrada.
    if let Some(leg) = already_paired.iter().find(|l| l.tx_id == payment.tx_id) {
        return Err(PairingError {
            code: CODE_ALREADY_PAIRED,
            message: format!(
                "pairing_already_paired: noha {} je už viazaná (link_id {}) — nohu nemožné \
                 viazať dvakrát; PK (book_id, tx_id) to isté zachytí aj pri priamomápise \
                 do projekcie (návrh V20, vzor #3243)",
                payment.tx_id, leg.link_id
            ),
        });
    }
    // 2. mena: faktúra a platba musia zdieľať menu (zrkadlí dve nohy
    //    prevodu v ich vlastnej mene).
    if invoice.currency != payment.currency {
        return Err(PairingError {
            code: CODE_CURRENCY_MISMATCH,
            message: format!(
                "pairing_currency_mismatch: faktúra {} je v {}, platba {} v {} — sčítavať \
                 sumy cez meny je fabrikácia",
                invoice.number, invoice.currency, payment.tx_id, payment.currency
            ),
        });
    }
    // 3. smer: druh faktúry určuje znamienko platby.
    if !payment_direction_ok(invoice.kind, payment.amount_minor) {
        return Err(PairingError {
            code: CODE_KIND_DIRECTION,
            message: format!(
                "pairing_kind_direction: faktúra {} je {:?} a platba {} má amount {} — \
                 issued sa páruje len s príjmom (> 0), received len s výdajom (< 0); \
                 nula nemá smer",
                invoice.number, invoice.kind, payment.tx_id, payment.amount_minor
            ),
        });
    }
    // 4. protistrana: zrkadlí `invoice_counterparty_required` (invoices.rs).
    match invoice.kind {
        InvoiceKind::Received => {
            let inv_cp = invoice.counterparty_id.as_deref().ok_or_else(|| PairingError {
                code: CODE_COUNTERPARTY_REQUIRED,
                message: format!(
                    "pairing_counterparty_required: prijatá faktúra {} nemá protistranu — \
                     DDL CHECK (invoices.rs:104) ju vyžaduje, bez nej sa záväzok nedá \
                     spárovať",
                    invoice.number
                ),
            })?;
            match payment.counterparty_id.as_deref() {
                None => {
                    return Err(PairingError {
                        code: CODE_COUNTERPARTY_REQUIRED,
                        message: format!(
                            "pairing_counterparty_required: platba {} nemá protistranu, ale \
                             záväzok {} patrí protistrane {inv_cp} — párovať bez protistrany \
                             je hádanie",
                            payment.tx_id, invoice.number
                        ),
                    });
                }
                Some(cp) if cp != inv_cp => {
                    return Err(PairingError {
                        code: CODE_COUNTERPARTY_REQUIRED,
                        message: format!(
                            "pairing_counterparty_required: platba {} patrí protistrane {cp}, \
                             záväzok {} patrí protistrane {inv_cp} — rôzne protistrany \
                             sa nesmú spárovať potichu",
                            payment.tx_id, invoice.number
                        ),
                    });
                }
                Some(_) => {}
            }
        }
        InvoiceKind::Issued => {
            if let (Some(ic), Some(pc)) = (
                invoice.counterparty_id.as_deref(),
                payment.counterparty_id.as_deref(),
            ) {
                if ic != pc {
                    return Err(PairingError {
                        code: CODE_COUNTERPARTY_REQUIRED,
                        message: format!(
                            "pairing_counterparty_required: pohľadávka {} patrí protistrane \
                             {ic}, platba {} protistrane {pc} — zhodná mena a suma \
                             neznamenajú, že platba patrí tejto faktúre",
                            invoice.number, payment.tx_id
                        ),
                    });
                }
            }
        }
    }
    // 5. sumy: i128 akumulácia; overflow pred overpaid (aritmetický fakt
    //    je pred limitom). Detail overpaid nesie OBE hodnoty (vzor
    //    `invoice_sum_mismatch`).
    let mut acc: i128 = 0;
    for leg in already_paired {
        acc += payment_magnitude_minor(leg.amount_minor);
        if acc > i64::MAX as i128 {
            return Err(PairingError {
                code: CODE_AMOUNT_OVERFLOW,
                message: format!(
                    "pairing_amount_overflow: súčet uhradených nôh prekročil i64 (i128 \
                     akumulátor = {acc}) — sčítanie v i64 by preteklo potichu (D-35)"
                ),
            });
        }
    }
    acc += payment_magnitude_minor(payment.amount_minor);
    if acc > i64::MAX as i128 {
        return Err(PairingError {
            code: CODE_AMOUNT_OVERFLOW,
            message: format!(
                "pairing_amount_overflow: súčet uhradených nôh vrátane platby {} prekročil \
                 i64 (i128 akumulátor = {acc}) — sčítanie v i64 by preteklo potichu (D-35)",
                payment.tx_id
            ),
        });
    }
    if acc > invoice.amount_minor as i128 {
        return Err(PairingError {
            code: CODE_OVERPAID,
            message: format!(
                "pairing_overpaid: súčet nôh {acc} presahuje sumu faktúry {} ({}), \
                 faktúra sa nesmie preplatiť potichu — preplatenie je samostatný doklad \
                 (dobropis), nie väzba",
                invoice.number, invoice.amount_minor
            ),
        });
    }
    Ok(())
}

/// Signál zhody jedného páru. VS sa porovnáva orezane a bez ohľadu na
/// veľkosť písmen (rovnaká hierarchia ako `lower(number)` pri faktúrach);
/// suma sa porovnáva ako **magnitúda** v i128. Bez signálu (ani VS, ani
/// suma) je výsledok [`Confidence::Ambiguous`] s dôvodom — nikdy
/// nevyberáme potichu. Mena/smer mimo → Ambiguous (pár sa nedá ani
/// validovať, nieto navrhnúť).
pub fn match_confidence(invoice: &InvoiceRef, payment: &PaymentCandidate) -> (Confidence, Vec<String>) {
    let mut reasons: Vec<String> = Vec::new();
    if invoice.currency != payment.currency {
        reasons.push(format!(
            "mena nesedí: faktúra {} je {}, platba {} je {}",
            invoice.number, invoice.currency, payment.tx_id, payment.currency
        ));
        return (Confidence::Ambiguous, reasons);
    }
    if !payment_direction_ok(invoice.kind, payment.amount_minor) {
        reasons.push(format!(
            "smer nesedí: faktúra {:?} ({}) očakáva opačné znamienko než platba {} (amount {})",
            invoice.kind, invoice.number, payment.tx_id, payment.amount_minor
        ));
        return (Confidence::Ambiguous, reasons);
    }
    let vs_match = payment
        .vs_ref
        .as_deref()
        .map(|vs| !vs.trim().is_empty() && vs.trim().eq_ignore_ascii_case(invoice.number.trim()))
        .unwrap_or(false);
    let amount_match =
        payment_magnitude_minor(payment.amount_minor) == invoice.amount_minor as i128;
    let cp_match = invoice.counterparty_id.is_some()
        && invoice.counterparty_id == payment.counterparty_id;
    if vs_match {
        reasons.push(format!(
            "VS `{}` sedí na číslo faktúry `{}` (bez ohľadu na veľkosť písmen)",
            payment.vs_ref.as_deref().unwrap_or_default(),
            invoice.number
        ));
    }
    if amount_match {
        reasons.push(format!(
            "suma {} sedí presne na sumu faktúry {}",
            payment_magnitude_minor(payment.amount_minor),
            invoice.amount_minor
        ));
    }
    if cp_match {
        reasons.push(format!(
            "protistrana {} sedí na protistranu faktúry",
            payment.counterparty_id.as_deref().unwrap_or_default()
        ));
    }
    let confidence = match (vs_match, amount_match) {
        (true, true) => Confidence::Exact,
        (true, false) => Confidence::VsOnly,
        (false, true) => Confidence::AmountOnly,
        (false, false) => {
            reasons.push(
                "žiadny signál: ani VS, ani suma nesedia — pár sa nesmie spárovať potichu".to_string(),
            );
            Confidence::Ambiguous
        }
    };
    (confidence, reasons)
}

/// Rebríček kandidátov pre jednu platbu. **Presne jeden** víťaz, alebo
/// hlasné [`CODE_AMBIGUOUS`]: dve faktúry rovnakej sily sa nikdy
/// nevyberajú podľa poradia, ID ani „krajšieho čísla“ (pravidlo proti
/// fabrikácii). Bez kandidáta so signálom je to tiež `pairing_ambiguous`
/// — nerozhodnuto je nerozhodnuto.
pub fn best_match<'a>(
    invoices: &'a [InvoiceRef],
    payment: &PaymentCandidate,
) -> Result<(&'a InvoiceRef, Confidence, Vec<String>), PairingError> {
    let rank = |c: Confidence| -> u8 {
        match c {
            Confidence::Exact => 3,
            Confidence::VsOnly => 2,
            Confidence::AmountOnly => 1,
            Confidence::Ambiguous => 0,
        }
    };
    let mut scored: Vec<(&InvoiceRef, u8, Confidence, Vec<String>)> = invoices
        .iter()
        .map(|inv| {
            let (c, r) = match_confidence(inv, payment);
            (inv, rank(c), c, r)
        })
        .filter(|(_, r, _, _)| *r > 0)
        .collect();
    if scored.is_empty() {
        return Err(PairingError {
            code: CODE_AMBIGUOUS,
            message: format!(
                "pairing_ambiguous: žiadna z {} faktúr nemá so platbou {} žiadny signál \
                 (VS ani suma) — vybrať najmenšie ID by bola fabrikácia",
                invoices.len(),
                payment.tx_id
            ),
        });
    }
    let best_rank = scored
        .iter()
        .map(|(_, r, _, _)| *r)
        .max()
        .expect("scored je po filteru neprazdny — maximum existuje");
    scored.retain(|(_, r, _, _)| *r == best_rank);
    if scored.len() > 1 {
        let ids: Vec<String> = scored
            .iter()
            .map(|(inv, _, _, _)| format!("{} (#{})", inv.invoice_id, inv.number))
            .collect();
        return Err(PairingError {
            code: CODE_AMBIGUOUS,
            message: format!(
                "pairing_ambiguous: so platbou {} kandidujú {} faktúry rovnakou silou — \
                 {} — nikoho nevyberáme; rozhoduje človek (UserConfirmation), nie rebríček",
                payment.tx_id,
                scored.len(),
                ids.join(", ")
            ),
        });
    }
    let (inv, _, confidence, reasons) = scored
        .into_iter()
        .next()
        .expect("scored je po retain práve jedna položka");
    Ok((inv, confidence, reasons))
}

/// Postaví návrh väzby: validácia páru, signál, deterministický `link_id`.
/// Bez signálu ([`Confidence::Ambiguous`]) odmieta [`CODE_AMBIGUOUS`] —
/// návrh bez dôvodu sa nepostaví. Výsledok je **návrh**: perzistuje sa len
/// po [`UserConfirmation`].
pub fn propose_pairing(
    invoice: &InvoiceRef,
    payment: &PaymentCandidate,
    already_paired: &[PairedLeg],
) -> Result<PairingProposal, PairingError> {
    validate_pairing(invoice, payment, already_paired)?;
    let (confidence, reasons) = match_confidence(invoice, payment);
    if confidence == Confidence::Ambiguous {
        return Err(PairingError {
            code: CODE_AMBIGUOUS,
            message: format!(
                "pairing_ambiguous: medzi faktúrou {} a platbou {} nie je signál ({}) — \
                 návrh bez signálu sa nestaví",
                invoice.number,
                payment.tx_id,
                reasons.join("; ")
            ),
        });
    }
    // magnitúda je ≤ i64::MAX, lebo `validate_pairing` už overila, že
    // súčet nôh (vrátane tejto) neprekročil i64 ani sumu faktúry (i64).
    let magnitude = payment_magnitude_minor(payment.amount_minor);
    Ok(PairingProposal {
        link_id: link_id(&payment.book_id, &invoice.invoice_id, &payment.tx_id),
        invoice_id: invoice.invoice_id.clone(),
        tx_ids: vec![payment.tx_id.clone()],
        proposed_amount_minor: magnitude as i64,
        currency: invoice.currency.clone(),
        confidence,
        reasons,
    })
}

// --- derivovaný status a aging ------------------------------------------------

/// Status úhrady je **derivácia zo súm**, nie zo stĺpca:
/// - `paid_sum >= total` → `Paid` (hranica **vrátane**: presná suma je
///   uhradená),
/// - `0 < paid_sum < total` → `PartiallyPaid` (aj po lehote — `Overdue`
///   je len pre nulovú úhradu, lebo partial hovorí „niečo prišlo“ a
///   zvyšok rieši aging, nie status),
/// - `paid_sum == 0 && today > due_date` → `Overdue` (prísne väčšie:
///   `due_date == today` **ešte nie je** po lehote — rovnaká hranica
///   ako strictly-greater u `required_approvers`, WI 264),
/// - inak `Unpaired`.
///
/// `due_date == None` → nikdy `Overdue`. Dátumy sú ISO `YYYY-MM-DD`,
/// lexikografické porovnanie = chronologické (stráž `is_iso_date`,
/// accounts.rs). Predpoklad: `paid_sum` je súčet magnitúd (≥ 0) z
/// [`sum_paid_minor`]; záporný je programová chyba, nie dátum.
/// Hranica platí pre `total >= 0`; faktúra so zápornou sumou (dobropis)
/// spĺňa `paid >= total` triviálne — jej životný cyklus je otvorená
/// otázka mimo tohto rezu.
pub fn derive_pairing_status(
    invoice_total_minor: i64,
    paid_sum_minor: i64,
    due_date: Option<&str>,
    today: &str,
) -> PairingStatus {
    debug_assert!(
        paid_sum_minor >= 0,
        "paid_sum je súčet magnitúd nôh — nikdy záporný"
    );
    let total = invoice_total_minor as i128;
    let paid = paid_sum_minor as i128;
    if paid >= total {
        PairingStatus::Paid
    } else if paid > 0 {
        PairingStatus::PartiallyPaid
    } else if due_date.is_some_and(|due| today > due) {
        PairingStatus::Overdue
    } else {
        PairingStatus::Unpaired
    }
}

/// Kôš omeškania v dňoch: `0`, `1-30`, `31-60`, `61-90`, `91+`.
/// **Záporné dni sú hlasný kód** [`CODE_AGING_NEGATIVE_DAYS`] — záporné
/// „omeškanie“ znamená „ešte nie je po lehote“ a nesmie spadnúť do
/// kôša `0`, ktorý tvrdí „0 dní omeškanie“ (tichý default by klamal).
pub fn aging_bucket(days_overdue: i64) -> Result<&'static str, PairingError> {
    if days_overdue < 0 {
        return Err(PairingError {
            code: CODE_AGING_NEGATIVE_DAYS,
            message: format!(
                "aging_negative_days: days_overdue = {days_overdue} je pred lehotou — \
                 záporné dni nepatria do kôša 0, ktorý tvrdí „0 dní omeškanie“"
            ),
        });
    }
    Ok(match days_overdue {
        0 => "0",
        1..=30 => "1-30",
        31..=60 => "31-60",
        61..=90 => "61-90",
        _ => "91+",
    })
}

// --- agregáty pohľadávok a záväzkov -------------------------------------------

/// Faktúra so svojím súčtom already-paired nôh (minor units, magnitúda).
#[derive(Debug, Clone, Copy)]
pub struct InvoicePaid<'a> {
    pub invoice: &'a InvoiceRef,
    pub paid_sum_minor: i64,
}

/// **Pohľadávky**: súčet `total - paid` cez `issued` faktúry.
/// Akumulátor i128 — súčet viacerých i64 faktúr bežne presiahne
/// i64::MAX a sčítanie v i64 by preteklo potichu. **Bez clampu:**
/// preplatená faktúra prispieje záporným zostatkom (preplatek ako
/// pohľadávka na vrátenie) — číslo hovorí, čo je, netajím ho clampom.
/// Predpoklad: volajúci podáva množinu v **tej istej mene** (rovnaká
/// zodpovednosť ako pri agregátoch `rest_dashboard`, ktoré sčítavajú
/// per-kniha).
pub fn receivables_total(items: &[InvoicePaid<'_>]) -> i128 {
    total_of(items, InvoiceKind::Issued)
}

/// **Záväzky**: to isté cez `received` faktúry.
pub fn payables_total(items: &[InvoicePaid<'_>]) -> i128 {
    total_of(items, InvoiceKind::Received)
}

fn total_of(items: &[InvoicePaid<'_>], kind: InvoiceKind) -> i128 {
    let mut acc: i128 = 0;
    for item in items {
        if item.invoice.kind != kind {
            continue;
        }
        acc += item.invoice.amount_minor as i128 - item.paid_sum_minor as i128;
    }
    acc
}

// ===========================================================================
// Write path — **WI 276 (F20.4 rez 2)**, písomné OK M2 #3365 (D-154)
// ===========================================================================
//
// Migrácia V20 + dve operácie (`payment_link_create`, `payment_link_unlink`),
// brána, aplikácia a feed súčtu. Prísna cesta (peniaze, D-100/D-120/D-147):
// DDL je presné znenie #3365 — `PRIMARY KEY (book_id, tx_id, invoice_id)`,
// noha je **dvojica** (platba, faktúra). Znamienková konvencia (#3362):
// `issued`↔príjem (kladná noha v `fin_transaction.amount`),
// `received`↔výdaj (záporná); `amount_minor` na nohe je **magnitúda**
// priradenia, znamienko nesie transakcia.

// --- op typy ----------------------------------------------------------------

/// Dva nové typy operácií. **Aditívne** — existujúce sa nepremenovali.
pub const PAYMENT_LINK_OP_TYPES: [&str; 2] = ["payment_link_create", "payment_link_unlink"];

pub fn is_payment_link_op(op_type: &str) -> bool {
    PAYMENT_LINK_OP_TYPES.contains(&op_type)
}

/// Obe operácie sú **manage-op** (matica owner|manager, nie účtovník —
/// zrkadlo výdavkového ramena v `role_allows`); `rest_accounts::require_action`
/// ich cez toto rozpozná a nečlenovi/nezmanažérovi dá 403 `not_manager`
/// (nie `not_member`) — WS aj REST hlásia ten istý kód (D-37).
pub fn is_manage_payment_link_op(op_type: &str) -> bool {
    PAYMENT_LINK_OP_TYPES.contains(&op_type)
}

// --- menovité kódy write pathu (D-64) ---------------------------------------

/// Pár (platba, faktúra) je už viazaný — živý, alebo v koši: PK
/// `(book_id, tx_id, invoice_id)` drží slot navždy (precedent #3243).
pub const CODE_LINK_EXISTS: &str = "payment_link_exists";
/// `payment_link_unlink` nad linkom bez živých nôh.
pub const CODE_LINK_NOT_FOUND: &str = "payment_link_not_found";
/// (a) Súčet živých nôh jednej platby + nová noha > `|fin_transaction.amount|`.
pub const CODE_OVERALLOCATES_TX: &str = "payment_link_overallocates_transaction";
/// (b) Súčet živých nôh jednej faktúry + nová noha > `fin_invoice.amount_minor`.
pub const CODE_OVERPAYS_INVOICE: &str = "payment_link_overpays_invoice";
/// (c) `amount_minor` nie je kladná magnitúda (analógia `expense_amount_positive`).
pub const CODE_AMOUNT_POSITIVE: &str = "payment_link_amount_positive";
/// (d) Mena nohy sa ne rovná mene transakcie **aj** faktúry — v tomto reze
/// nie je FX, všetky tri sa musia rovnať (#3365).
pub const CODE_LEG_CURRENCY_MISMATCH: &str = "payment_link_currency_mismatch";
/// Tvar: `trashed_on` pri unlinku musí byť dátum `YYYY-MM-DD`.
pub const CODE_TRASHED_ON: &str = "payment_link_trashed_on";
/// Tvar: `currency` musí byť 3 veľké písmená (analógia `expense_currency`).
pub const CODE_CURRENCY_SHAPE: &str = "payment_link_currency";

// --- migrácia V20 -------------------------------------------------------------

/// DDL v znení schválenom #3365. **Trojsĺpcový PK** — noha je dvojica
/// (platba, faktúra), jedna platba uhrádza viac faktúr a čiastočné platby
/// sedia. `CHECK (amount_minor > 0)` je poistka pri priamom zápise;
/// invarianty **súčtu** (a)/(b) DB `CHECK` nevie vyjadriť (agregát cez
/// iné riadky) — stráži ich brána pred zápisom, nie `CHECK`. FK na
/// `tx_id`/`invoice_id` stráže **brána, nie `FOREIGN KEY`** (precedent
/// `fin_tx_split` V6 a `fin_transfer_link` V16). `trashed_on` aditívne
/// hneď pri CREATE (D-09); unlink = kôš na všetky živé riadky `link_id`
/// naraz, žiadny hard DELETE.
pub const MIGRATION_V20: &str = "
CREATE TABLE fin_payment_link (book_id TEXT NOT NULL, tx_id TEXT NOT NULL, link_id TEXT NOT NULL,
  invoice_id TEXT NOT NULL, amount_minor INTEGER NOT NULL CHECK(amount_minor > 0),
  kind TEXT NOT NULL DEFAULT 'payment' CHECK(kind IN ('payment')),
  created_at INTEGER NOT NULL, created_by TEXT NOT NULL, trashed_on TEXT,
  PRIMARY KEY (book_id, tx_id, invoice_id)) STRICT;
CREATE UNIQUE INDEX fin_payment_link_leg_live ON fin_payment_link (book_id, link_id, tx_id) WHERE trashed_on IS NULL;
CREATE INDEX fin_payment_link_invoice ON fin_payment_link (book_id, invoice_id) WHERE trashed_on IS NULL;
";

// --- tvar (jedno overovanie pre WS aj REST, D-37) -----------------------------

const CREATE_KEYS: &[&str] = &["tx_id", "invoice_id", "amount_minor", "currency"];
const UNLINK_KEYS: &[&str] = &["link_id", "trashed_on"];

/// Tvar operácie — **jedno** overovanie pre WS aj REST (D-37). Pravidlá
/// závislé od stavu (existencia nôh, viazanie, súčty, mena) sú až v bráne.
pub fn validate_shape(op_type: &str, data: &Value, mode: ParseMode) -> Result<(), ModuleOpError> {
    match op_type {
        "payment_link_create" => {
            reject_unknown_keys(data, CREATE_KEYS, mode)?;
            req_uuid(data, "tx_id")?;
            req_uuid(data, "invoice_id")?;
            req_amount_positive(data)?;
            req_currency(data)?;
        }
        "payment_link_unlink" => {
            reject_unknown_keys(data, UNLINK_KEYS, mode)?;
            req_uuid(data, "link_id")?;
            if let Some(v) = data.get("trashed_on") {
                if !matches!(v.as_str(), Some(s) if is_iso_date(s)) {
                    return Err(ModuleOpError::new(format!(
                        "{CODE_TRASHED_ON}: trashed_on musi byt datum YYYY-MM-DD (dostali ste {v})"
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// (c) `amount_minor` je **magnitúda** priradenia: nula aj záporná hodnota
/// sú tá istá chyba tvaru ako `expense_amount_positive` — znamienko má
/// transakcia, noha ho niesť nesmie (inak by `SUM` cez nohy zmysluplne
/// neklesal a invariant (b) šiel okolo nuly).
fn req_amount_positive(data: &Value) -> Result<i64, ModuleOpError> {
    let n = data.get("amount_minor").and_then(Value::as_i64).ok_or_else(|| {
        ModuleOpError::new(format!(
            "{CODE_AMOUNT_POSITIVE}: amount_minor musi byt cele cislo v minor units (D-35)"
        ))
    })?;
    if n == 0 {
        return Err(ModuleOpError::new(format!(
            "{CODE_AMOUNT_POSITIVE}: amount_minor je 0 — noha s nulovou magnitúdou nič nehradí"
        )));
    }
    if n < 0 {
        return Err(ModuleOpError::new(format!(
            "{CODE_AMOUNT_POSITIVE}: amount_minor je {n} — noha nesie magnitudu, znamienko ma transakcia"
        )));
    }
    Ok(n)
}

/// Mena nohy: 3 veľké ASCII písmená (rovnaká abeceda ako `expense_currency`,
/// `invoice_currency`); existencia v `fin_currency` sa nekontroluje.
fn req_currency(data: &Value) -> Result<String, ModuleOpError> {
    let s = req_uuid_free_str(data, "currency")?;
    if s.len() != 3 || !s.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(ModuleOpError::new(format!(
            "{CODE_CURRENCY_SHAPE}: currency musí byť 3 veľké písmená (ISO 4217 alebo vlastná)"
        )));
    }
    Ok(s)
}

/// `fields::req_str` (zdieľaný, WI 445) je `pub(super)`-úroveň prístupu cez `req_uuid`;
/// tu potrebujeme reťazec bez UUID podmienky — rovnaké správanie, iný
/// tvarový kód (D-64: menovitý kód, nie `fin.op:`).
fn req_uuid_free_str(data: &Value, key: &str) -> Result<String, ModuleOpError> {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ModuleOpError::new(format!("fin.op: data.{key} musi byt retazec")))
}

// --- brána (so stavom; jediné dvere pre WS aj REST, D-37) --------------------

/// Brána prepojenia: existencia knihy a role (owner|manager, inak 403
/// `not_manager` — WS aj REST), existencia a kôš oboch nôh, **menová
/// invarianta (d)** a **súčtové invarianty (a)/(b)** pred zápisom. DB
/// `CHECK` nedokáže sčítať cez iné riadky — to je práca brány (#3365).
/// Súčty počítame v i128 a len cez **živé** nohy (`trashed_on IS NULL`,
/// D-09: koš nesmie zostať v súčte).
pub fn gate(
    conn: &Connection,
    op: &FinOp,
    author: &str,
    book_known: bool,
) -> Result<(), ModuleOpError> {
    if !is_payment_link_op(&op.op_type) {
        return Ok(());
    }
    if !book_known {
        return Err(ModuleOpError::new("book_not_found: kniha neexistuje"));
    }
    // rovnaké čítanie role ako `accounts::gate` / `expenses::gate` — iná
    // cesta by mohla povoliť niečo, čo druhá zamietla (D-37)
    let role = super::member_role(conn, &op.book_id, author)
        .map_err(|e| ModuleOpError::new(e.to_string()))?
        .unwrap_or_default();
    let role = super::canonical_role(&role);
    let action = op.op_type.as_str();
    if !role_allows(role, action) {
        // prepojenie spravuje Vlastník/Správca (zrkadlo výdavkového ramena);
        // `require_action` rozpozná manage-op cez `is_manage_payment_link_op`,
        // takže WS aj REST hlásia ten istý kód
        return Err(ModuleOpError::new(format!(
            "not_manager: rola {role} nesmie {action} (prepojenie platby s fakturou spravuje len Vlastnik/Spravca)"
        )));
    }

    match action {
        "payment_link_create" => {
            let tx_id = req_uuid(&op.data, "tx_id")?;
            let invoice_id = req_uuid(&op.data, "invoice_id")?;
            let amount = req_amount_positive(&op.data)?;
            let currency = req_currency(&op.data)?;
            // (1) slot dvojice obsadený — živý, alebo koš: PK drží slot
            // navždy (rovnaká logika ako `transfer_leg_already_linked`,
            // #3243: noha sa nikdy znova neviaže)
            if let Some((link, trashed)) = pair_row(conn, &op.book_id, &tx_id, &invoice_id)? {
                let koš = match trashed {
                    Some(t) => format!(" — v koši od {t}"),
                    None => String::new(),
                };
                return Err(ModuleOpError::new(format!(
                    "{CODE_LINK_EXISTS}: dvojica (platba {tx_id}, faktúra {invoice_id}) je už viazaná (link_id {link}){koš} — PK (book_id, tx_id, invoice_id) drží slot (#3365)"
                )));
            }
            // (2) platba existuje a nie je v koši (D-09)
            let Some((tx_amount, tx_trashed, tx_currency)) = tx_row(conn, &op.book_id, &tx_id)?
            else {
                return Err(ModuleOpError::new(format!(
                    "txn_not_found: platba {tx_id} nie je transakciou knihy {}",
                    op.book_id
                )));
            };
            if tx_trashed.is_some() {
                return Err(ModuleOpError::new(format!(
                    "tx_trashed: k transakcii {tx_id} v koši nedám nohu prepojenia (D-36)"
                )));
            }
            // (3) faktúra existuje a nie je v koši
            let Some((inv_amount, inv_trashed, inv_currency)) =
                invoice_row(conn, &op.book_id, &invoice_id)?
            else {
                return Err(ModuleOpError::new(format!(
                    "invoice_not_found: faktúra {invoice_id} nie je faktúrou knihy {}",
                    op.book_id
                )));
            };
            if inv_trashed.is_some() {
                return Err(ModuleOpError::new(format!(
                    "invoice_trashed: faktúra {invoice_id} je v koši — prepojenie je zakázané (D-36)"
                )));
            }
            // (4) menová invarianta (d): noha = mena transakcie = mena
            // faktúry. V tomto reze **nie je FX** (#3365) — tri meny sa
            // musia rovnať, žiadny prevod sa nerobí a žiadny kurz sa
            // nepoužíva.
            if currency != tx_currency || currency != inv_currency {
                return Err(ModuleOpError::new(format!(
                    "{CODE_LEG_CURRENCY_MISMATCH}: noha {currency}, transakcia {tx_currency}, faktúra {inv_currency} — v tomto režime žiadny FX, všetky tri sa musia rovnať (#3365)"
                )));
            }
            // (5a) súčet živých nôh platby + noha ≤ |amount| transakcie.
            // Magnitúda v i128 (`payment_magnitude_minor`): `|i64::MIN|` sa
            // do i64 nezmestí.
            let sum_tx = sum_live_legs(conn, "tx_id", &op.book_id, &tx_id)? + i128::from(amount);
            let cap_tx = payment_magnitude_minor(tx_amount);
            if sum_tx > cap_tx {
                return Err(ModuleOpError::new(format!(
                    "{CODE_OVERALLOCATES_TX}: súčet živých noh platby {tx_id} + noha {amount} = {sum_tx} presahuje magnitúdu platby {cap_tx}"
                )));
            }
            // (5b) súčet živých nôh faktúry + noha ≤ suma faktúry
            let sum_inv =
                sum_live_legs(conn, "invoice_id", &op.book_id, &invoice_id)? + i128::from(amount);
            let cap_inv = i128::from(inv_amount);
            if sum_inv > cap_inv {
                return Err(ModuleOpError::new(format!(
                    "{CODE_OVERPAYS_INVOICE}: súčet živých noh faktúry {invoice_id} + noha {amount} = {sum_inv} presahuje sumu faktúry {cap_inv}"
                )));
            }
        }
        "payment_link_unlink" => {
            let link = req_uuid(&op.data, "link_id")?;
            let live: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM fin_payment_link \
                     WHERE book_id = ?1 AND link_id = ?2 AND trashed_on IS NULL",
                    params![op.book_id, link],
                    |r| r.get(0),
                )
                .map_err(|e| ModuleOpError::new(e.to_string()))?;
            if live == 0 {
                return Err(ModuleOpError::new(format!(
                    "{CODE_LINK_NOT_FOUND}: link {link} nemá živé nohy (unlink je operácia nad živým linkom)"
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Riadok dvojice — **bez** filtra `trashed_on`: PK drží slot aj po unlinku
/// (#3243), takže brána sa pýta presne to, čo stráž index/PK.
fn pair_row(
    conn: &Connection,
    book_id: &str,
    tx_id: &str,
    invoice_id: &str,
) -> Result<Option<(String, Option<String>)>, ModuleOpError> {
    conn.query_row(
        "SELECT link_id, trashed_on FROM fin_payment_link \
         WHERE book_id = ?1 AND tx_id = ?2 AND invoice_id = ?3",
        params![book_id, tx_id, invoice_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Platba: `amount` (minor units so znamienkom), kôš a **mena účtu**
/// (transakcia menu nemá — zdieľa ju s účtom, `fin_account.currency`).
fn tx_row(
    conn: &Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<Option<(i64, Option<String>, String)>, ModuleOpError> {
    conn.query_row(
        "SELECT t.amount, t.trashed_on, a.currency \
         FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 AND t.tx_id = ?2",
        params![book_id, tx_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Faktúra: suma (minor units), kôš, mena.
fn invoice_row(
    conn: &Connection,
    book_id: &str,
    invoice_id: &str,
) -> Result<Option<(i64, Option<String>, String)>, ModuleOpError> {
    conn.query_row(
        "SELECT amount_minor, trashed_on, currency FROM fin_invoice \
         WHERE book_id = ?1 AND invoice_id = ?2",
        params![book_id, invoice_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(|e| ModuleOpError::new(e.to_string()))
}

/// Súčet **živých** nôh (i128, D-35) podľa stĺpca `tx_id`, alebo
/// `invoice_id`. Dva explicitné dotazy, nie interpolácia — stĺpec nie je
/// údaj používateľa.
fn sum_live_legs(
    conn: &Connection,
    col: &str,
    book_id: &str,
    id: &str,
) -> Result<i128, ModuleOpError> {
    let sql = format!(
        "SELECT amount_minor FROM fin_payment_link \
         WHERE book_id = ?1 AND {col} = ?2 AND trashed_on IS NULL"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| ModuleOpError::new(e.to_string()))?;
    let rows = stmt
        .query_map(params![book_id, id], |r| r.get::<_, i64>(0))
        .map_err(|e| ModuleOpError::new(e.to_string()))?;
    let mut acc: i128 = 0;
    for v in rows {
        acc += i128::from(v.map_err(|e| ModuleOpError::new(e.to_string()))?);
    }
    Ok(acc)
}

// --- aplikácia (čistá funkcia logu, D-35) ------------------------------------

/// Aplikuj operáciu na projekciu. `link_id` sa **neradí z dát** — je to
/// deterministická derivácia zoradeného dvojice ([`link_id`]), takže
/// idempotentný import nemôže vytvoriť druhý link k tej istej dvojici a
/// rebuild z logu dostane tú istú identitu (D-35).
pub fn apply(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    match op.op_type.as_str() {
        "payment_link_create" => apply_create(conn, op),
        "payment_link_unlink" => apply_unlink(conn, op),
        _ => Ok(()),
    }
}

fn apply_create(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let tx_id = super::accounts::text_of(op, "tx_id")?;
    let invoice_id = super::accounts::text_of(op, "invoice_id")?;
    let amount = op
        .data
        .get("amount_minor")
        .and_then(Value::as_i64)
        .ok_or_else(|| super::sql_err("payment_link: amount_minor chyba"))?;
    let link = link_id(&op.book_id, &invoice_id, &tx_id);
    conn.execute(
        "INSERT INTO fin_payment_link (book_id, tx_id, link_id, invoice_id, amount_minor, \
                kind, created_at, created_by) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'payment', ?6, ?7)",
        params![op.book_id, tx_id, link, invoice_id, amount, op.ts, op.by],
    )?;
    Ok(())
}

/// **Unlink = unlink celého linku, nie nohy:** `trashed_on` sadá na všetky
/// živé riadky `link_id` naraz (rovnaká operácia ako
/// `transfer_link::trash_pair_for_tx`); žiadny hard DELETE (D-09). Návrat
/// z koša neexistuje — PK drží slot navždy (#3243/#3365).
fn apply_unlink(conn: &Connection, op: &FinOp) -> Result<(), StoreError> {
    let link = super::accounts::text_of(op, "link_id")?;
    let when = match op.data.get("trashed_on") {
        Some(Value::String(s)) => s.clone(),
        _ => super::rest_accounts::iso_from_secs(op.ts),
    };
    conn.execute(
        "UPDATE fin_payment_link SET trashed_on = ?1 \
         WHERE book_id = ?2 AND link_id = ?3 AND trashed_on IS NULL",
        params![when, op.book_id, link],
    )?;
    Ok(())
}

// --- feed súčtu (D-35: rebuild = recompute) -----------------------------------

/// Nohy prepojenia sú obsah knihy — feed ich musí zahŕňať (bump
/// `FIN_PROJECTION_VERSION` 14 -> 15, rovnaký defekt meria
/// `wi124_rebuild_z_logu_zahrna_prijemcov`). Poradie podľa PK
/// (`tx_id, invoice_id`) — deterministické.
pub fn checksum_feed(
    feed: &mut dyn FnMut(&str, &str, usize) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    feed(
        "fin_payment_link",
        "SELECT tx_id, link_id, invoice_id, amount_minor, kind, created_at, created_by, \
                trashed_on \
         FROM fin_payment_link WHERE book_id = ?1 ORDER BY tx_id, invoice_id",
        8,
    )
}
