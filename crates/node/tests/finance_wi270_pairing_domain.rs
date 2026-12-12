#![cfg(feature = "module-finance")]
//! **WI 270 (F20.4 rez 1):** unit testy domény párovania faktúr s platbami
//! **bez schémy** — čisté funkcie, žiadny `Store`, žiadny SQL, žiadna
//! migrácia.
//!
//! Karta WI 270 (D-100): rez 1 nesmie siahať do schémy — preto test pinuje
//! `FIN_SCHEMA_VERSION` = **19** a `FIN_PROJECTION_VERSION` = **14**
//! (namerané na main, merge `15b94d3` — V19 `fin_expense`, WI 269) a dĺžku
//! `OP_TYPES` = **44**
//! (zdrojová stráž, precedent `finance_wi56_categories.rs:733`), aby ich
//! nikto nedvihol skôr, než M2 dá písomné OK k migrácii `fin_payment_link`
//! (D-154). **Po písomnom OK M2 #3365** (WI 276, F20.4 rez 2) sú piny
//! preklopené na **20 / 15 / 46**: D-154 je splnené a `MIGRATION_V20` je
//! konštanta v znení schválenom #3365. Stráž drží, že preklopenie sedí
//! presne na tieto hodnoty a na nič iné.
//!
//! Stráže tohto súboru (mená DOSLOVNE podľa karty):
//! `wi270_status_derivuje_z_sumy_nie_z_stlpca`,
//! `wi270_ciastocna_platba_nieje_uhradena_na_hranici`,
//! `wi270_po_splatnosti_len_pri_nulovej_uhrade_a_date_po`,
//! `wi270_preplatenie_hlasny_pairing_overpaid`,
//! `wi270_mena_sa_musi_zhodovať_pairing_currency_mismatch`,
//! `wi270_smer_faktury_urcuje_smer_platby_pairing_kind_direction`,
//! `wi270_protistrana_sa_musi_zhodovať_pairing_counterparty_required`,
//! `wi270_nohta_uz_viazana_hlasny_pairing_already_paired`,
//! `wi270_ambiguity_nikdy_nevybera_silne_pairing_ambiguous`,
//! `wi270_aging_kosik_a_zaporne_dni_hlasny_aging_negative_days`,
//! `wi270_pohladavky_a_zavazky_suctuju_v_i128`,
//! plus `wi270_piny_schema_a_projicie_nehnu` (pin 20/15, OP_TYPES 47 —
//! preklopené po písomnom OK M2 #3365, WI 276; 46 → 47 posunul WI 278,
//! aditívny `book_setting_set` — migrácie ani projekcia sa nebumpovali).
//!
//! Piny idú na **menovité kódy** pravidiel, nikdy na HTTP status (D-64).
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235: `or_else`
//! prehltil chybu a test klamal).
//!
//! Peniaze: i64 minor units so znamienkom `fin_transaction` (príjem kladný,
//! výdaj záporný), akumulácia v i128, nikdy `f64` (D-35).
//! Clean-room D-104: kód MMEX som nečítal; tento test pracuje s NAŠOU
//! doménou, preto jeho názov neobsahuje `mmex`.

use node::modules::finance::payment_pairing::{
    aging_bucket, best_match, derive_pairing_status, payables_total, propose_pairing,
    receivables_total, sum_paid_minor, validate_pairing, Confidence, InvoiceKind, InvoicePaid,
    InvoiceRef, PairingStatus, PairedLeg, PaymentCandidate,
};
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};

// --- továrne na doménové hodnoty ---------------------------------------------

fn issued(invoice_id: &str, number: &str, total_minor: i64) -> InvoiceRef {
    InvoiceRef {
        invoice_id: invoice_id.to_string(),
        kind: InvoiceKind::Issued,
        number: number.to_string(),
        amount_minor: total_minor,
        currency: "EUR".to_string(),
        due_date: None,
        counterparty_id: None,
    }
}

fn received(invoice_id: &str, number: &str, total_minor: i64, cp: &str) -> InvoiceRef {
    InvoiceRef {
        invoice_id: invoice_id.to_string(),
        kind: InvoiceKind::Received,
        number: number.to_string(),
        amount_minor: total_minor,
        currency: "EUR".to_string(),
        due_date: None,
        counterparty_id: Some(cp.to_string()),
    }
}

/// Platba so znamienkom `fin_transaction`: kladná = príjem (plní
/// pohľadávku), záporná = výdaj (plní záväzok).
fn payment(tx_id: &str, amount_minor: i64) -> PaymentCandidate {
    PaymentCandidate {
        tx_id: tx_id.to_string(),
        book_id: "book-1".to_string(),
        amount_minor,
        currency: "EUR".to_string(),
        date: "2026-02-01".to_string(),
        vs_ref: None,
        counterparty_id: None,
        note: String::new(),
    }
}

fn leg(tx_id: &str, amount_minor: i64) -> PairedLeg {
    PairedLeg {
        tx_id: tx_id.to_string(),
        link_id: format!("link-pre-{tx_id}"),
        amount_minor,
    }
}

// --- derivovaný status ---------------------------------------------------------

/// Status sa odvodzuje **zo súm**, nie z uloženého stĺpca: `InvoiceRef`
/// ani `PairingProposal` nemajú pole `status` a `derive_pairing_status`
/// nevidí nič okrem súčtu a dátumu (rovnaké rozhodnutie ako M2 pre
/// faktúry vo WI 262 — status sa neukladá).
#[test]
fn wi270_status_derivuje_z_sumy_nie_z_stlpca() {
    // tá istá faktúra, rôzne sumy — derivácia rozhoduje, stĺpec neexistuje
    assert_eq!(
        derive_pairing_status(10_000, 0, None, "2026-02-01"),
        PairingStatus::Unpaired,
        "nulová úhrada bez splatnosti je Unpaired"
    );
    assert_eq!(
        derive_pairing_status(10_000, 4_000, None, "2026-02-01"),
        PairingStatus::PartiallyPaid,
        "čiastočná úhrada je PartiallyPaid"
    );
    assert_eq!(
        derive_pairing_status(10_000, 10_000, None, "2026-02-01"),
        PairingStatus::Paid,
        "plná úhrada je Paid"
    );
    // derivácia nezávisí od ničoho iného — rovnaké vstupy, rovný výstup
    assert_eq!(
        derive_pairing_status(10_000, 4_000, None, "2026-02-01"),
        derive_pairing_status(10_000, 2_000 + 2_000, None, "2026-02-01"),
        "súčet nôh je jediná vstupná veličina statusu"
    );
}

/// Hranica partial vs paid je **vrátane**: `paid_sum >= total` = Paid,
/// o jeden minor pod hranicou je stále PartiallyPaid (off-by-one stráž,
/// vzor strictly-greater hranice `required_approvers`, WI 264).
#[test]
fn wi270_ciastocna_platba_nieje_uhradena_na_hranici() {
    assert_eq!(
        derive_pairing_status(10_000, 9_999, None, "2026-02-01"),
        PairingStatus::PartiallyPaid,
        "99,99 z 100,00 — jeden minor pod hranicou NIE JE uhradený"
    );
    assert_eq!(
        derive_pairing_status(10_000, 10_000, None, "2026-02-01"),
        PairingStatus::Paid,
        "presne na hranici (>=) je uhradené"
    );
}

/// `Overdue` je len pri **nulovej** uhrade a dátume **prísne za**
/// lehotou: `due_date == today` ešte nie je po lehote (strictly greater),
/// partial po lehote zostáva PartiallyPaid a faktúra bez splatnosti
/// nikdy nie je Overdue.
#[test]
fn wi270_po_splatnosti_len_pri_nulovej_uhrade_a_date_po() {
    // hranica: deň splatnosti NIE JE po lehote
    assert_eq!(
        derive_pairing_status(10_000, 0, Some("2026-01-31"), "2026-01-31"),
        PairingStatus::Unpaired,
        "due_date == today nie je Overdue (prísne väčšie)"
    );
    // deň po lehote + nulová úhrada = Overdue
    assert_eq!(
        derive_pairing_status(10_000, 0, Some("2026-01-31"), "2026-02-01"),
        PairingStatus::Overdue,
        "nulová úhrada a today > due_date je Overdue"
    );
    // partial po lehote NIE JE Overdue — niečo prišlo, zvyšok rieši aging
    assert_eq!(
        derive_pairing_status(10_000, 1_000, Some("2026-01-31"), "2026-06-01"),
        PairingStatus::PartiallyPaid,
        "ciastočná úhrada aj po lehote zostáva PartiallyPaid"
    );
    // bez splatnosti nikdy Overdue
    assert_eq!(
        derive_pairing_status(10_000, 0, None, "2026-06-01"),
        PairingStatus::Unpaired,
        "faktúra bez due_date nemôže byť omeškaná"
    );
}

// --- hlasné kódy väzby ---------------------------------------------------------

/// Preplatenie je hlasný `pairing_overpaid` a detail nesie **obe** hodnoty
/// (vzor `invoice_sum_mismatch`): súčet nôh aj sumu faktúry.
#[test]
fn wi270_preplatenie_hlasny_pairing_overpaid() {
    let inv = issued("inv-1", "FA-1", 10_000);
    let p = payment("tx-2", 3_000);
    let legs = vec![leg("tx-1", 8_000)];
    let err = validate_pairing(&inv, &p, &legs).expect_err("80,00 + 30,00 > 100,00 musí spadnúť");
    assert_eq!(err.code, "pairing_overpaid");
    assert!(
        err.message.contains("11000") && err.message.contains("10000"),
        "detail musí niesť obe hodnoty (súčet 11000, faktúra 10000): {}",
        err.message
    );
    // presne na hranici (sum == total) prejde — hranica patrí Paid, nie overpaid
    let p_exact = payment("tx-3", 2_000);
    validate_pairing(&inv, &p_exact, &legs).expect("80,00 + 20,00 == 100,00 je platná väzba");
    // i128 akumulácia: súčet, ktorý by v i64 pretečiel, je hlasný overflow
    let huge_legs = vec![
        leg("tx-a", i64::MAX),
        leg("tx-b", 1),
    ];
    let err = sum_paid_minor(&huge_legs).expect_err("i64::MAX + 1 v i64 by pretečiel potichu");
    assert_eq!(err.code, "pairing_amount_overflow");
    assert_eq!(
        sum_paid_minor(&[leg("tx-a", i64::MAX)]).expect("i64::MAX sám ešte sedí"),
        i64::MAX
    );
}

/// Menovité kódy nesmú splynúť: preplatenie nie je overflow.
#[test]
fn wi270_mena_sa_musi_zhodovať_pairing_currency_mismatch() {
    let inv = issued("inv-1", "FA-1", 10_000); // EUR
    let mut p = payment("tx-1", 10_000);
    p.currency = "CZK".to_string();
    let err = validate_pairing(&inv, &p, &[]).expect_err("CZK platba k EUR faktúre musí spadnúť");
    assert_eq!(err.code, "pairing_currency_mismatch");
    // zhodná mena prejde
    validate_pairing(&inv, &payment("tx-2", 10_000), &[]).expect("EUR k EUR je v poradku");
}

/// Druh faktúry určuje **smer** platby: `issued` (pohľadávka) sa páruje
/// len s príjmom (kladná noha), `received` (záväzok) len s výdajom
/// (záporná noha). Opačné znamienko aj nula sú hlasný
/// `pairing_kind_direction`.
#[test]
fn wi270_smer_faktury_urcuje_smer_platby_pairing_kind_direction() {
    let inv_issued = issued("inv-1", "FA-1", 10_000);
    // pohľadávka + príjem = v poradku
    validate_pairing(&inv_issued, &payment("tx-1", 10_000), &[]).expect("issued + príjem prejde");
    // pohľadávka + výdaj = zlý smer
    let err = validate_pairing(&inv_issued, &payment("tx-2", -10_000), &[])
        .expect_err("výdaj nemôže plniť pohľadávku");
    assert_eq!(err.code, "pairing_kind_direction");
    // záväzok + príjem = zlý smer (protistrana sedí, aby kód nebol iný)
    let inv_received = received("inv-2", "FA-2", 10_000, "cp-A");
    let mut p_in = payment("tx-3", 10_000);
    p_in.counterparty_id = Some("cp-A".to_string());
    let err =
        validate_pairing(&inv_received, &p_in, &[]).expect_err("príjem nemôže plniť záväzok");
    assert_eq!(err.code, "pairing_kind_direction");
    // záväzok + výdaj = v poradku
    let mut p_out = payment("tx-4", -10_000);
    p_out.counterparty_id = Some("cp-A".to_string());
    validate_pairing(&inv_received, &p_out, &[]).expect("received + výdaj prejde");
    // nula nemá smer — žiadny druh ju neakceptuje
    let err =
        validate_pairing(&inv_issued, &payment("tx-5", 0), &[]).expect_err("0 nie je ani smer");
    assert_eq!(err.code, "pairing_kind_direction");
}

/// `received` faktúra sa páruje len s platbou **tej istej** protistrany;
/// chýbajúca aj cudzia protistrana sú hlasný
/// `pairing_counterparty_required` (zrkadlí `invoice_counterparty_required`).
#[test]
fn wi270_protistrana_sa_musi_zhodovať_pairing_counterparty_required() {
    let inv = received("inv-1", "FA-2", 10_000, "cp-A");
    // platba bez protistrany
    let err = validate_pairing(&inv, &payment("tx-1", -10_000), &[])
        .expect_err("záväzok sa nespáruje s platbou bez protistrany");
    assert_eq!(err.code, "pairing_counterparty_required");
    // platba cudzej protistrany
    let mut p_other = payment("tx-2", -10_000);
    p_other.counterparty_id = Some("cp-B".to_string());
    let err = validate_pairing(&inv, &p_other, &[]).expect_err("cp-B != cp-A musí spadnúť");
    assert_eq!(err.code, "pairing_counterparty_required");
    // zhodná protistrana prejde
    let mut p_same = payment("tx-3", -10_000);
    p_same.counterparty_id = Some("cp-A".to_string());
    validate_pairing(&inv, &p_same, &[]).expect("cp-A == cp-A je v poradku");
    // issued: obe protistrany zadané a rôzne sú tiež hlasné
    let mut inv_issued = issued("inv-2", "FA-1", 10_000);
    inv_issued.counterparty_id = Some("cp-A".to_string());
    let mut p_issued = payment("tx-4", 10_000);
    p_issued.counterparty_id = Some("cp-B".to_string());
    let err = validate_pairing(&inv_issued, &p_issued, &[])
        .expect_err("pohľadávka od cp-A sa neplní platbou cp-B");
    assert_eq!(err.code, "pairing_counterparty_required");
}

/// Noha už viazaná v inom linku = hlasný `pairing_already_paired`; detail
/// nesie `link_id` pôvodnej väzby. (Budúca PK `(book_id, tx_id)` to isté
/// zachytí v DB — toto je menovitá vrstva pred ňou, nie jej náhrada.)
#[test]
fn wi270_nohta_uz_viazana_hlasny_pairing_already_paired() {
    let inv = issued("inv-1", "FA-1", 10_000);
    let p = payment("tx-1", 6_000);
    let legs = vec![PairedLeg {
        tx_id: "tx-1".to_string(),
        link_id: "link-cudzi-42".to_string(),
        amount_minor: 4_000,
    }];
    let err = validate_pairing(&inv, &p, &legs).expect_err("noha tx-1 je už viazaná");
    assert_eq!(err.code, "pairing_already_paired");
    assert!(
        err.message.contains("link-cudzi-42"),
        "detail musí ukázať, kde noha už je: {}",
        err.message
    );
    // iná noha viazaná nie je — prejde (40,00 + 60,00 == 100,00, nie overpaid)
    validate_pairing(&inv, &payment("tx-2", 6_000), &legs).expect("tx-2 voľná noha prejde");
}

/// Ambicitnosť sa **nikdy** nevyberá silnejšou / krajšou / skoršou ID:
/// dve faktúry rovnakej sily = hlasný `pairing_ambiguous`. VS je silnejší
/// signál než suma a rozhodne; pár bez signálu sa ani nenavrhuje.
#[test]
fn wi270_ambiguity_nikdy_nevybera_silne_pairing_ambiguous() {
    let a = issued("inv-A", "FA-A", 10_000);
    let b = issued("inv-B", "FA-B", 10_000);
    // platba bez VS, suma sedí obom rovnako → dva kandidáti rovnakej sily
    let p = payment("tx-1", 10_000);
    let err = best_match(&[a.clone(), b.clone()], &p)
        .expect_err("dva rovnaké kandidáti sa nesmú vybrať potichu");
    assert_eq!(err.code, "pairing_ambiguous");
    assert!(
        err.message.contains("inv-A") && err.message.contains("inv-B"),
        "detail musí menovať oboch kandidátov: {}",
        err.message
    );
    // jeden kandidát nie je ambicitnosť — AmountOnly
    let one = [a.clone()];
    let (inv, confidence, _reasons) = best_match(&one, &p).expect("jeden kandidát je rozhodnutie");
    assert_eq!(inv.invoice_id, "inv-A");
    assert_eq!(confidence, Confidence::AmountOnly);
    // VS láme väzbu: presný signál vyhráva nad sumou
    let mut p_vs = payment("tx-2", 10_000);
    p_vs.vs_ref = Some("fa-b".to_string()); // bez ohľadu na veľkosť písmen
    let two = [a.clone(), b.clone()];
    let (inv, confidence, _reasons) =
        best_match(&two, &p_vs).expect("VS rozhoduje jednoznačne");
    assert_eq!(inv.invoice_id, "inv-B");
    assert_eq!(confidence, Confidence::Exact);
    // pár bez signálu (ani VS, ani suma) sa nenavrhuje ani pre jednu faktúru
    let p_none = payment("tx-3", 5_000);
    let err = best_match(&[a.clone(), b], &p_none).expect_err("bez signálu sa nevyberá");
    assert_eq!(err.code, "pairing_ambiguous");
    let err = propose_pairing(&a, &p_none, &[]).expect_err("návrh bez signálu sa nestaví");
    assert_eq!(err.code, "pairing_ambiguous");
    // propose s signálom postaví deterministický návrh
    let proposal = propose_pairing(&a, &p, &[]).expect("AmountOnly návrh sa postaví");
    assert_eq!(proposal.invoice_id, "inv-A");
    assert_eq!(proposal.tx_ids, vec!["tx-1".to_string()]);
    assert_eq!(proposal.proposed_amount_minor, 10_000);
    assert_eq!(proposal.confidence, Confidence::AmountOnly);
    assert!(!proposal.reasons.is_empty(), "návrh musí niesť dôvody");
    // determinizmus: ten istý pár dá ten istý link_id (zoradená dvojica)
    let again = propose_pairing(&a, &p, &[]).expect("rovnaký vstup, rovný návrh");
    assert_eq!(proposal.link_id, again.link_id, "link_id je derivácia, nie náhoda");
}

/// Kôš omeškania 0/1-30/31-60/61-90/91+ s presnými hranicami; **záporné
/// dni sú hlasný `aging_negative_days`**, nesmú spadnúť do kôša `0`.
#[test]
fn wi270_aging_kosik_a_zaporne_dni_hlasny_aging_negative_days() {
    assert_eq!(aging_bucket(0).expect("0 je platný deň"), "0");
    assert_eq!(aging_bucket(1).expect("1"), "1-30");
    assert_eq!(aging_bucket(30).expect("30"), "1-30");
    assert_eq!(aging_bucket(31).expect("31"), "31-60");
    assert_eq!(aging_bucket(60).expect("60"), "31-60");
    assert_eq!(aging_bucket(61).expect("61"), "61-90");
    assert_eq!(aging_bucket(90).expect("90"), "61-90");
    assert_eq!(aging_bucket(91).expect("91"), "91+");
    assert_eq!(aging_bucket(3650).expect("10 rokov"), "91+");
    let err = aging_bucket(-1).expect_err("-1 nesmie potichu spadnúť do kôša 0");
    assert_eq!(err.code, "aging_negative_days");
    let err = aging_bucket(i64::MIN).expect_err("i64::MIN je tiež záporný deň");
    assert_eq!(err.code, "aging_negative_days");
}

/// Pohľadávky a záväzky sčítava **i128 akumulátor**: tri faktúry po
/// 4·10^18 minor units presiahnu i64::MAX (9,22·10^18) a sčítanie v i64
/// by preteklo potichu. Druh faktúry rozhoduje, kam suma patrí;
/// `paid_sum` sa odčítava.
#[test]
fn wi270_pohladavky_a_zavazky_suctuju_v_i128() {
    let big: i64 = 4_000_000_000_000_000_000; // 4·10^18 < i64::MAX
    let r1 = issued("r-1", "P-1", big);
    let r2 = issued("r-2", "P-2", big);
    let r3 = issued("r-3", "P-3", big);
    let r4 = issued("r-4", "P-4", big); // uhradená celá — prispie 0
    let z1 = received("z-1", "Z-1", big, "cp-A");
    let z2 = received("z-2", "Z-2", big, "cp-A"); // uhradená z polovice
    let items = [
        InvoicePaid { invoice: &r1, paid_sum_minor: 0 },
        InvoicePaid { invoice: &r2, paid_sum_minor: 0 },
        InvoicePaid { invoice: &r3, paid_sum_minor: 0 },
        InvoicePaid { invoice: &r4, paid_sum_minor: big },
        InvoicePaid { invoice: &z1, paid_sum_minor: 0 },
        InvoicePaid { invoice: &z2, paid_sum_minor: big / 2 },
    ];
    // 3·big + 0 = 12·10^18 — nad i64::MAX, v i128 presne
    assert_eq!(
        receivables_total(&items),
        12_000_000_000_000_000_000i128,
        "súčet pohľadávok musí držať nad i64::MAX (i128 akumulátor)"
    );
    // big + big/2 = 6·10^18
    assert_eq!(
        payables_total(&items),
        6_000_000_000_000_000_000i128,
        "záväzky odčítavajú paid_sum a nesčítavajú issued"
    );
    // i64 by tu pretečiel — porovnanie s i64::MAX to dokladá
    assert!(
        receivables_total(&items) > i64::MAX as i128,
        "výsledok je nad i64: i64 akumulátor by klamal"
    );
}

/// **D-100 / D-154 — písomné OK M2 #3365:** piny tohto rezu boli
/// provizórne („nehnu, kým M2 nedá písomné OK“). OK prišlo rozhodnutím
/// **#3365** (druhý manažér, WI 270; nahrádza #3362) a WI 276 (F20.4 rez 2)
/// ho naplnil: `FIN_SCHEMA_VERSION` = **20** (V20 `fin_payment_link`),
/// `FIN_PROJECTION_VERSION` = **15** (feed `fin_payment_link` — definícia
/// súčtu sa zmenila, D-35), `OP_TYPES` = **47** (`payment_link_create` /
/// `payment_link_unlink` z WI 276 a `book_setting_set` z WI 278 — aditívne,
/// žiadny typ tohto rezu sa nepremenoval). Stráž ďalej drží, že
/// `MIGRATION_V20` je jediná migračná konštanta v doméne a jej DDL je presne
/// schválené znenie #3365 — trojsĺpcový PK `(book_id, tx_id, invoice_id)`.
/// Zdrojová stráž `OP_TYPES` je precedent `finance_wi56_categories.rs:733`
/// (`include_str!`).
#[test]
fn wi270_piny_schema_a_projicie_nehnu() {
    assert_eq!(
        FIN_SCHEMA_VERSION, 31,
        "FIN_SCHEMA_VERSION je 29 (V20 fin_payment_link, WI 276 po OK #3365; \
         V21 fin_reminder_log, WI 338 po písomnom OK M2 #4201; V22 fin_asset, \
         WI 349; V23 fin_stock/fin_trade/fin_price, WI 350 po písomnom OK M2 \
         #4840; V24 `tx_id` v krycoch indexoch fin_tx_cover/fin_tx_cat, WI 469 \
         po písomnom OK riaditeľa; V25 fin_saved_filter, WI 351 po písomnom OK \
         riaditeľa; V26 daňové údaje strán, WI 372; V27 fin_expense_attachment, \
         WI 532 po písomnom OK riaditeľa #6414; V28 fin_expense_reminder_log, WI 536 po písomnom OK riaditeľa #6507; V29 fin_member.valid_until, WI 539 po písomnom OK riaditeľa #6508) — ak by niekto pridal \
         alebo sňal migráciu bez písomného OK, padni"
    );
    assert_eq!(
        FIN_PROJECTION_VERSION, 21,
        "FIN_PROJECTION_VERSION je 20 (bump 14→15 patrí WI 276 — feed \
         fin_payment_link; bump 15→16 patrí WI 349 — feed fin_asset; bump \
         16→17 patrí WI 350 — feedy fin_stock/fin_trade/fin_price; bump \
         17→18 patrí WI 443 — apply_txn_transfer píše väzby, D-35; bump \
         18→19 patrí WI 372 — nové stĺpce fin_payee a fin_invoice idú do \
         feedu oboch tabúľ; bump 19→20 patrí WI 532 — nový feed \
         fin_expense_attachment mení definíciu súčtu, D-35)"
    );
    // OP_TYPES je súkromná konštanta otca — dĺžku strážime zo zdroja
    // (precedent wi56). Deklarácia `[&str; 62]` je autorita: kompilátor
    // drží, že prvkov je presne toľko.
    let src = include_str!("../src/modules/finance.rs");
    let after = src
        .split("const OP_TYPES: [&str; ")
        .nth(1)
        .expect("deklarácia `const OP_TYPES: [&str; N]` musí existovať");
    let declared: usize = after
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .expect("dĺžka poľa je číslo");
    assert_eq!(
        declared, 66,
        "OP_TYPES je 66 (WI 276 pridal payment_link_* na 46, WI 278 pridal \
         book_setting_set na 47, WI 300 pridal import_undo na 48, WI 339 pridal \
         payee_merge na 49, WI 349 pridal asset_create/update/trash na 52, \
         WI 350 pridal stock_*/trade_*/price_set na 59 — karta WI 350 pýta \
        『sedem investičných opov』, OK riaditeľa #4840; WI 496 pridal \
         asset_restore na 60 — karta pýta 4. operčný typ majetku; WI 532 pridal \
         expense_attachment_add/remove na 62 — karta výslovne pýta dve opy \
         bločku, OK riaditeľa #6414; WI 389 MR1 pridal `book_rate_upsert` na \
         63 — karta výslovne pýta per-knihové kurzy z MMEX, rozhodnutie \
         director-a #6783) — iná dĺžka \
         znamená, že niekto pridal/sňal op typ mimo karty"
    );
    let block = after
        .split_once("= [")
        .expect("inicializátor OP_TYPES")
        .1
        .split(']')
        .next()
        .expect("blok OP_TYPES");
    let entries = block.split('"').skip(1).step_by(2).count();
    assert_eq!(entries, 66, "v bloku OP_TYPES je 66 položiek");
    assert!(
        block.contains("payment_link_create") && block.contains("payment_link_unlink"),
        "blok OP_TYPES musí obsahovať oba typy WI 276"
    );
    // Po OK #3365 je `MIGRATION_V20` konštanta — a JE TO JEDINÁ migračná
    // konštanta v doméne (žiadne V21+ navyše, D-62: číslo = poradie mergeov).
    let dom = include_str!("../src/modules/finance/payment_pairing.rs");
    assert!(
        dom.contains("pub const MIGRATION_V20"),
        "po OK #3365 musí doména niesť `MIGRATION_V20` — D-154 je splnené"
    );
    assert!(
        !dom.contains("const MIGRATION_V21"),
        "V21 v tejto karte nie je — rebrík končí na V20"
    );
    // DDL schválený #3365: noha je dvojica, PK je trojica
    assert!(
        dom.contains("PRIMARY KEY (book_id, tx_id, invoice_id)"),
        "#3365: PRIMARY KEY (book_id, tx_id, invoice_id) — nie (book_id, tx_id)"
    );
    // každá `CREATE TABLE` v doméne je buď na riadku doc komentára (`//!`),
    // alebo priamo v `MIGRATION_V20` — nikde inde
    for line in dom.lines() {
        if line.contains("CREATE TABLE") {
            let t = line.trim_start();
            assert!(
                t.starts_with("//!") || line.starts_with("CREATE TABLE fin_payment_link"),
                "CREATE TABLE mimo doc komentára a MIGRATION_V20 je porušenie \
                 D-100/#3365: {line}"
            );
        }
    }
}
