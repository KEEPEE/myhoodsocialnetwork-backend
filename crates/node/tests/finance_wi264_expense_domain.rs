#![cfg(feature = "module-finance")]
//! **WI 264 (F20.2-1):** unit testy domény schvaľovania výdavkov **bez
//! schémy** — čisté funkcie, žiadny `Store`, žiadna REST. Jediné DB, na
//! ktoré siahajú, je in-memory `fin_setting` pre čítač politiky
//! [`policy_raw`] (od WI 403 — pin východiskového počtu 1 podľa #4775).
//!
//! Karta WI 264 (D-149): tento rez nesmie siahať do schémy. Test pinuje
//! `FIN_SCHEMA_VERSION` = **17** (po V17 `fin_invoice`, merge `04fff11`)
//! a `FIN_PROJECTION_VERSION` = **13**, aby ich nikto omylom
//! nedvihol skôr, než M2 povie OK k migrácii `fin_expense`/
//! `fin_expense_approval` (D-100, návrh #3253).
//!
//! **WI 403 (rozhodnutie directora #4820):** mŕtvy rebrík počtu
//! schvaľovateľov — `required_approvers`, `missing_approvers`,
//! `derive_status`, `ApprovalLimits` a pomenované prahy — bol zmazaný,
//! nie napájaný. Produkčné kvórum počítá `required_approvers_for` nad
//! `policy_raw`; status derivuje `derive_status_from_counts`. Pojmové
//! stráže tohto súboru sú preto prepísané na živú dvojicu; stráž
//! `wi264_limit_urcuje_pocet_schvalovatelov` testovala čisto
//! dvojstupňovú matematiku mŕtveho rebríka (dva prahy, 1→2→3) a zmizla
//! spolu s ním.
//!
//! Stráže tohto súboru (mená DOSLOVNE podľa karty):
//! `wi264_self_approve_zakazeny_hlasny_expense_self_approval_forbidden`,
//! `wi264_z_konocneho_stavu_ziadny_prechod_expense_status_terminal`,
//! `wi264_zamietnutie_bez_dovodu_hlasny_expense_rejection_reason_required`,
//! `wi264_status_derivuje_z_rozhodnuti_nie_z_stlpca`,
//! `wi264_schvalenie_plati_az_po_required_approvers`,
//! `wi264_hranicna_suma_limitu_nezmeni_pocet_schvalovatelov_o_1`,
//! `wi264_duplicitny_approver_nesmie_doplnit_chybajuci_hlas`,
//! plus `wi264_piny_schema_a_projicie_nehnu` (pin 17/13).
//!
//! Piny idú na **menovité kódy** pravidiel, nikdy na HTTP status (D-64).
//! V guard testoch nie je `or_else` ani `unwrap_or` (WI 235: `or_else`
//! prehltil chybu a test klamal).
//!
//! Peniaze: i64 **minor units** (D-35), nikdy `f64`, nikdy tiché `2`
//! (WI 222) — hranicový test to musí chytiť.
//! Clean-room D-104: kód MMEX som nečítal; tento test pracuje s NAŠOU
//! doménou, preto jeho názov neobsahuje `mmex` (D-104 sa viaže len na
//! MMEX literály).

use node::modules::finance::expenses::{
    allowed_transition, derive_status_from_counts, policy_raw, required_approvers_for,
    validate_decision, ApprovalDecision, Decision, DEFAULT_REQUIRED_APPROVERS, Expense,
    ExpenseStatus, Policy, MIGRATION_V19,
};
use node::modules::finance::{FIN_PROJECTION_VERSION, FIN_SCHEMA_VERSION};

fn expense(amount_minor: i64) -> Expense {
    Expense {
        requester: "alice".to_string(),
        amount_minor,
        currency: "EUR".to_string(),
        category: "drobne-nakupy".to_string(),
        payee: "potraviny".to_string(),
        purpose: "obed pre tím".to_string(),
        receipt_ref: Some("uctenka-001".to_string()),
        created_at: "2026-11-29T10:00:00Z".to_string(),
        created_by: "alice".to_string(),
    }
}

fn approve(approver: &str) -> ApprovalDecision {
    ApprovalDecision {
        approver: approver.to_string(),
        decision: Decision::Approved,
        reason: String::new(),
        decided_at: "2026-11-29T11:00:00Z".to_string(),
    }
}

fn reject(approver: &str, reason: &str) -> ApprovalDecision {
    ApprovalDecision {
        approver: approver.to_string(),
        decision: Decision::Rejected,
        reason: reason.to_string(),
        decided_at: "2026-11-29T11:00:00Z".to_string(),
    }
}

/// Pin: schéma sa tohto rezu netýka. **Nekrechý tvar (doktrína wi258/wi263,
/// N1 z review #3313):** presný pin `== 17` praskne pri každom ďalšom
/// schválenom reze (D-153: V18 = F20.3 projekty, V19 = F20.2-2 výdavky),
/// takže test nesmie tvrdiť rovnosť. Tvrdenie WI 264 je len spodná medza:
/// rebrík už obsahuje V17 faktúry a nesmie zaostať; bump je v poradku,
/// lebo D-100 (OK druhého manažéra) stráže migrácie sám — nie tento test.
#[test]
fn wi264_piny_schema_a_projicie_nehnu() {
    const _: () = assert!(
        FIN_SCHEMA_VERSION >= 17,
        "V17 (fin_invoice, WI 262) musí byť v rebríku; vyššia verzia je v poradku"
    );
    const _: () = assert!(
        FIN_PROJECTION_VERSION >= 13,
        "definícia projekcie nesmie zaostať pod 13; bump vyšší je v poradku"
    );
}

// `wi264_limit_urcuje_pocet_schvalovatelov` (dvojstupňová matematika
// mŕtveho rebríka: prahy 500/5000 v hlavných jednotkách, 1→2→3) zmizol
// spolu s rebríkom — WI 403, rozhodnutie directora #4820.

/// Zákaz self-approve: hlas `approver == requester` sa odmieta menovitým
/// kódom `expense_self_approval_forbidden` — nie HTTP číslom (D-64).
#[test]
fn wi264_self_approve_zakazeny_hlasny_expense_self_approval_forbidden() {
    let e = expense(10_000);
    let prior: [ApprovalDecision; 0] = [];
    // self-approve schválením
    let err = validate_decision(&e, &prior, &approve("alice"))
        .expect_err("requester nesmie schváliť vlastnú žiadosť");
    assert_eq!(err.code, "expense_self_approval_forbidden");
    assert!(
        err.message.starts_with("expense_self_approval_forbidden"),
        "message musí začínať menovitým kódom (vzor transfer_leg_already_linked): {err:?}"
    );
    // self-approve zamietnutím — zákaz platí pre oba smery hlasu
    let err2 = validate_decision(&e, &prior, &reject("alice", "nesúhlasím"))
        .expect_err("requester nesmie ani zamietnuť vlastnú žiadosť");
    assert_eq!(err2.code, "expense_self_approval_forbidden");
    // cudzí hlas prejde — brána neodmieta všetko
    validate_decision(&e, &prior, &approve("bob")).expect("cudzí hlas má prejsť");
}

/// Z konečného stavu (`Approved`/`Rejected`/`Cancelled`) nevedie žiadny
/// prechod — hlasný `expense_status_terminal`. Z `Pending` voľba cieľa
/// funguje.
#[test]
fn wi264_z_konocneho_stavu_ziadny_prechod_expense_status_terminal() {
    use ExpenseStatus::*;
    // povolené prechody z Pending
    allowed_transition(Pending, Approved).expect("pending -> approved je povolený");
    allowed_transition(Pending, Rejected).expect("pending -> rejected je povolený");
    allowed_transition(Pending, Cancelled).expect("pending -> cancelled je povolený");
    // z každého koncového stavu do každého cieľa (vrátane seba) = terminal
    for from in [Approved, Rejected, Cancelled] {
        for to in [Pending, Approved, Rejected, Cancelled] {
            let err = allowed_transition(from, to)
                .expect_err(&format!("z koncového {from:?} nesmie viesť prechod k {to:?}"));
            assert_eq!(err.code, "expense_status_terminal");
        }
    }
    // Pending -> Pending nie je koncový, ale nie je ani v povolenej množine
    let err = allowed_transition(Pending, Pending)
        .expect_err("pending -> pending nie je prechod, ktorý by niečo menil");
    assert_eq!(err.code, "expense_status_transition_invalid");
}

/// Zamietnutie bez dôvodu (prázdny aj whitespace-only reťazec) sa odmieta
/// menovitým kódom `expense_rejection_reason_required`.
#[test]
fn wi264_zamietnutie_bez_dovodu_hlasny_expense_rejection_reason_required() {
    let e = expense(10_000);
    let prior: [ApprovalDecision; 0] = [];
    let err = validate_decision(&e, &prior, &reject("bob", ""))
        .expect_err("zamietnutie bez dôvodu nesmie prejsť");
    assert_eq!(err.code, "expense_rejection_reason_required");
    let err_ws = validate_decision(&e, &prior, &reject("bob", "   \t "))
        .expect_err("whitespace nie je dôvod");
    assert_eq!(err_ws.code, "expense_rejection_reason_required");
    // zamietnutie s dôvodom prejde; schválenie bez dôvodu tiež (dôvod
    // povinný je len pri zamietnutí)
    validate_decision(&e, &prior, &reject("bob", "účet pre rok 2027")).expect("s dôvodom prejde");
    validate_decision(&e, &prior, &approve("bob")).expect("schválenie bez dôvodu prejde");
}

/// Status je **derivovaný** z rozhodnutí, nie z uloženého stĺpca: stĺpec
/// `status` je cache a odvodenie beží nad počtmi rozhodnutí — tou istou
/// funkciou, ktorou počítá brána aj prepočet cache
/// (`recompute_status_cache`). WI 403 (#4820): pinované na živo nad
/// `derive_status_from_counts` + `required_approvers_for`.
#[test]
fn wi264_status_derivuje_z_rozhodnuti_nie_z_stlpca() {
    // politika: 750 EUR (75_000 minor) je nad prahom 500 EUR → required = 2
    let p = Policy { required_over: 50_000, required_approvers: 2 };
    assert_eq!(required_approvers_for(75_000, p), 2, "nad prahom treba 2 hlasy");
    assert_eq!(derive_status_from_counts("pending", 0, 0, 2), "pending", "bez hlasov čaká");
    assert_eq!(
        derive_status_from_counts("pending", 1, 0, 2),
        "pending",
        "jeden z dvoch hlasov nedáva schválenie"
    );
    assert_eq!(
        derive_status_from_counts("pending", 2, 0, 2),
        "approved",
        "dva distinct hlasy = schválené"
    );
    assert_eq!(
        derive_status_from_counts("pending", 1, 1, 2),
        "rejected",
        "jedno zamietnutie vetovalo"
    );
    // zrušenie je udalosť, nie rozhodnutie — drží sa pred akýmkoľvek počtom
    assert_eq!(
        derive_status_from_counts("cancelled", 2, 0, 2),
        "cancelled",
        "zrušenie ukončuje žiadosť"
    );
}

/// Schválenie platí až po dosiahnutí `required_approvers`; dovtedy status
/// ostáva `pending`. WI 403 (#4820): pinované na živo — koľko hlasov
/// treba povie `required_approvers_for`, ako sa to vyhodnotí povie
/// `derive_status_from_counts`.
#[test]
fn wi264_schvalenie_plati_az_po_required_approvers() {
    // politika: nad 500 EUR treba 3 schvaľovateľov; 7 500 EUR je nad prahom
    let p = Policy { required_over: 50_000, required_approvers: 3 };
    assert_eq!(required_approvers_for(750_000, p), 3, "nad prahom treba 3 hlasy");
    assert_eq!(derive_status_from_counts("pending", 1, 0, 3), "pending", "1 z 3 nestačí");
    assert_eq!(derive_status_from_counts("pending", 2, 0, 3), "pending", "2 z 3 nestačí");
    assert_eq!(derive_status_from_counts("pending", 3, 0, 3), "approved", "3 z 3 = schválené");
}

/// Hranica prahu: suma presne NA prahu ešte prah **neprekročila**
/// (strictly greater); až +1 minor unit nad prahom dvíha počet
/// schvaľovateľov. Stráž voči off-by-one a voči floatu (D-35).
/// WI 403 (#4820): pinované na živo nad `required_approvers_for`;
/// mŕtvy prevod prahu z hlavných jednotiek cez `scale` zmizol spolu s
/// rebríkom — `required_over` je minor units priamo.
#[test]
fn wi264_hranicna_suma_limitu_nezmeni_pocet_schvalovatelov_o_1() {
    let p = Policy { required_over: 50_000, required_approvers: 2 };
    assert_eq!(required_approvers_for(50_000, p), 1, "presne na prahu = ešte 1");
    assert_eq!(required_approvers_for(50_001, p), 2, "+1 minor nad prahom = 2");
    // Východiskový počet podľa #4775 (WI 402): kľúč v `fin_setting` **nie
    // je** → `policy_raw` vráti default 1, nie tiché 2. Číta sa tou istou
    // funkciou ako brána, nie vlastným dotazom.
    let conn = rusqlite::Connection::open_in_memory().expect("in-memory kniha");
    conn.execute_batch(MIGRATION_V19).expect("DDL V19 musí sedieť");
    let default = policy_raw(&conn, "book-1").expect("default politiky sa musí dať prečítať");
    assert_eq!(
        default,
        Policy { required_over: 0, required_approvers: DEFAULT_REQUIRED_APPROVERS },
        "absencia kľúčov = východisková politika #4775"
    );
    assert_eq!(DEFAULT_REQUIRED_APPROVERS, 1, "#4775: východiskový počet schvaľovateľov je 1");
    assert_eq!(required_approvers_for(1, default), 1, "východisková kniha: aj nad nulovým prahom stačí 1");
}

/// Duplicitný approver nesmie doplniť chýbajúci hlas: brána druhý hlas
/// toho istého človeka odmietne menovitým kódom a v zdroji pravdy
/// (`fin_expense_approval`, PK `(book_id, expense_id, approver_id)`)
/// duplikát ani nemôže vzniknúť — počty hlasov teda ostávajú jeden a
/// derivácia nepovedá `Approved`. WI 403 (#4820): derivácia pinovaná na
/// živo nad `derive_status_from_counts`.
#[test]
fn wi264_duplicitny_approver_nesmie_doplnit_chybajuci_hlas() {
    // 750 EUR → required = 2 (politika s prahom 500 EUR)
    let e = expense(75_000);
    let prior = [approve("bob")];
    let err = validate_decision(&e, &prior, &approve("bob"))
        .expect_err("druhý hlas toho istého človeka nesmie prejsť bránou");
    assert_eq!(err.code, "expense_duplicate_approver");
    // duplikát do zdroja pravdy nevstúpil → počítadlo vidí stále jeden hlas
    let p = Policy { required_over: 50_000, required_approvers: 2 };
    assert_eq!(required_approvers_for(e.amount_minor, p), 2);
    assert_eq!(
        derive_status_from_counts("pending", 1, 0, 2),
        "pending",
        "bob × 2 nie je bob + carol"
    );
}
