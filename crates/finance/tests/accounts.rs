//! Testy doménovej vrstvy účtov (MYHSN-78 / F18c).
//!
//! Testy sú **integračné** (`tests/`), teda volajú výhradne verejné API —
//! presne tak, ako ho bude volať M1 pri migrácii `version 3`. Čo test nesmie
//! robiť, je siahať na súkromné polia: práve to dokazuje, že invarianty
//! nedokáže obísť ani volajúci z iného crate.
//!
//! Testy sú čisté: žiadny systémový čas, žiadne I/O, žiadna náhoda.

use finance::{
    Account, AccountBook, AccountDraft, AccountError, AccountId, AccountOp, AccountOpKind,
    AccountPatch, AccountRole, AccountStatus, AccountType, BookId, CreditLine,
    Credentials, CredentialsInput, Currency, CurrencyPair, Date, Field, GroupKey, Money,
    NavigatorQuery, NavigatorSettings, OpEnvelope, Posting, PostingState, RatePolicy, RateRecord,
    StatementLock, TxId, Utilization, balances, build_navigator, AccountPostings,
    CustomAccountType,
};
use rust_decimal_macros::dec;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Pomocníci
// ---------------------------------------------------------------------------

const BOOK: BookId = BookId(1);

fn eur() -> Currency {
    Currency::iso("EUR").unwrap()
}
fn czk() -> Currency {
    Currency::iso("CZK").unwrap()
}
fn jpy() -> Currency {
    Currency::iso("JPY").unwrap()
}
fn d(s: &str) -> Date {
    Date::from_iso(s).unwrap()
}
fn eur_money(minor: i64) -> Money {
    Money::new(minor, eur())
}
fn aid(n: u64) -> AccountId {
    AccountId(n)
}
fn tx(n: u64) -> TxId {
    TxId(n)
}

fn op(op_id: u64, at: &str, kind: AccountOpKind) -> AccountOp {
    AccountOp::new(OpEnvelope::new(op_id, d(at), BOOK), kind)
}

fn draft(name: &str, ty: AccountType, currency: Currency, initial: i64, at: &str) -> AccountDraft {
    AccountDraft::new(
        name,
        ty,
        currency.clone(),
        Money::new(initial, currency),
        d(at),
    )
}

fn create(op_id: u64, at: &str, account: AccountId, dr: AccountDraft) -> AccountOp {
    op(
        op_id,
        at,
        AccountOpKind::CreateAccount {
            account,
            draft: dr,
        },
    )
}

/// Vlastné názvy sekcií pre `NavigatorSettings::section_labels`.
fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Kniha s jedným EUR účtom (počiatočný zostatok 100,00 EUR od 2026-01-01).
fn book_with_eur_account(initial: i64) -> AccountBook {
    let book = AccountBook::new(BOOK, eur());
    book.apply(&create(
        1,
        "2026-01-01",
        aid(1),
        draft("Hlavný", AccountType::Checking, eur(), initial, "2026-01-01"),
    ))
    .expect("založenie účtu")
}

// ---------------------------------------------------------------------------
// 1. Typy účtov: 7 vstavaných + vlastný; typ je po založení nemenný
// ---------------------------------------------------------------------------

#[test]
fn all_seven_builtin_types_and_a_custom_type_can_be_created() {
    let builtins = [
        (AccountType::Cash, "cash", "Hotovosť"),
        (AccountType::Checking, "checking", "Bežný"),
        (AccountType::CreditCard, "credit_card", "Kreditná karta"),
        (AccountType::Loan, "loan", "Úver"),
        (AccountType::TermDeposit, "term_deposit", "Termínovaný"),
        (AccountType::Investment, "investment", "Investičný"),
        (AccountType::Asset, "asset", "Majetkový"),
    ];
    assert_eq!(builtins.len(), 7, "bežných vstavaných typov je presne sedem (historický Shares má vlastné testy v 1b)");

    let mut book = AccountBook::new(BOOK, eur());
    for (index, (ty, key, label)) in builtins.iter().enumerate() {
        assert_eq!(ty.key(), *key);
        assert_eq!(ty.label(), *label);
        let id = aid(index as u64 + 1);
        book = book
            .apply(&create(
                index as u64 + 1,
                "2026-01-01",
                id,
                draft(label, ty.clone(), eur(), 0, "2026-01-01"),
            ))
            .unwrap_or_else(|e| panic!("založenie {label} zlyhalo: {e}"));
        assert_eq!(book.account(id).unwrap().account_type(), ty);
    }

    // vlastný typ: názov, ikona a sekcia pre zoskupenie
    let custom = AccountType::Custom(
        CustomAccountType::new("Sporiteľný vklad", "Vklady", Some("piggy")).unwrap(),
    );
    assert_eq!(custom.key(), "custom:sporiteľný vklad");
    assert_eq!(custom.label(), "Sporiteľný vklad");
    assert_eq!(custom.icon(), Some("piggy"));
    // zoskupuje sa podľa sekcie, nie podľa názvu typu
    assert_eq!(custom.group_key(), GroupKey::Section("vklady".into()));

    book = book
        .apply(&create(
            8,
            "2026-01-01",
            aid(8),
            draft("Moje vklady", custom.clone(), eur(), 0, "2026-01-01"),
        ))
        .expect("vlastný typ");
    assert_eq!(book.account(aid(8)).unwrap().account_type(), &custom);
    assert_eq!(book.account_count(), 8);
}

#[test]
fn custom_type_requires_name_and_section() {
    assert_eq!(
        CustomAccountType::new("", "Vklady", None),
        Err(AccountError::CustomTypeIncomplete { missing: "name" })
    );
    assert_eq!(
        CustomAccountType::new("Něco", "   ", None),
        Err(AccountError::CustomTypeIncomplete { missing: "section" })
    );
}

#[test]
fn two_different_custom_types_can_share_one_section() {
    let a = AccountType::Custom(CustomAccountType::new("Bitcoin", "Krypto", None).unwrap());
    let b = AccountType::Custom(CustomAccountType::new("Akcie", "Krypto", None).unwrap());
    assert_ne!(a.key(), b.key());
    assert_eq!(a.group_key(), b.group_key());
}

#[test]
fn changing_type_after_creation_is_an_error_via_dedicated_op() {
    let book = book_with_eur_account(10_000);
    let err = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::ChangeAccountType {
                account: aid(1),
                to: AccountType::CreditCard,
            },
        ))
        .expect_err("zmena typu musí byť chyba, nie tichý súhlas");
    // doslovné znenie invariantu
    assert_eq!(
        err,
        AccountError::TypeImmutable {
            account: AccountId(1),
            current: "checking".into(),
            requested: "credit_card".into(),
        }
    );
    // kniha ostala nedotknutá
    assert_eq!(
        book.account(aid(1)).unwrap().account_type(),
        &AccountType::Checking
    );
}

#[test]
fn changing_type_after_creation_is_an_error_via_patch_too() {
    let book = book_with_eur_account(10_000);
    let patch = AccountPatch {
        account_type: Some(AccountType::Asset),
        ..Default::default()
    };
    let err = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(1),
                patch,
            },
        ))
        .expect_err("patch s iným typom musí zlyhať");
    assert_eq!(
        err,
        AccountError::TypeImmutable {
            account: AccountId(1),
            current: "checking".into(),
            requested: "asset".into(),
        }
    );
}

#[test]
fn sending_the_same_type_back_is_a_noop_not_an_error() {
    // M1 pošle celý účet späť — rovnaký typ nesmie byť chyba, inak by sa
    // nedal použiť bežný round-trip.
    let book = book_with_eur_account(10_000);
    let patch = AccountPatch {
        account_type: Some(AccountType::Checking),
        favorite: Some(true),
        ..Default::default()
    };
    let next = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(1),
                patch,
            },
        ))
        .expect("rovnaký typ je no-op");
    assert!(next.account(aid(1)).unwrap().favorite);
    assert_eq!(
        next.account(aid(1)).unwrap().account_type(),
        &AccountType::Checking
    );
}

// ---------------------------------------------------------------------------
// 1b. Historický typ Shares: import áno, bežné založenie nie (doc 1018 §2.3)
// ---------------------------------------------------------------------------

#[test]
fn shares_is_historical_and_rejected_by_regular_creation() {
    assert!(AccountType::Shares.is_historical());
    // Brána nesmie mýliť: žiadny bežný ani vlastný typ historický nie je.
    let ordinary = [
        AccountType::Cash,
        AccountType::Checking,
        AccountType::CreditCard,
        AccountType::Loan,
        AccountType::TermDeposit,
        AccountType::Investment,
        AccountType::Asset,
        AccountType::Custom(CustomAccountType::new("X", "Y", None).unwrap()),
    ];
    for ty in &ordinary {
        assert!(!ty.is_historical(), "{ty} nie je historický typ");
    }

    let book = AccountBook::new(BOOK, eur());
    let err = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("Děděné podíly", AccountType::Shares, eur(), 0, "2026-01-01"),
        ))
        .expect_err("Shares sa nesmie dať založiť bežnou operáciou");
    assert_eq!(
        err,
        AccountError::HistoricalTypeNotAllowed {
            account_type: "shares".into(),
        }
    );
    assert_eq!(book.account_count(), 0, "zamietnutie nenechá čiastočný stav");
}

#[test]
fn shares_account_enters_the_book_only_through_the_import_operation() {
    let book = AccountBook::new(BOOK, eur());
    // bežná cesta: tá istá chyba ako v predchádzajúcom teste
    let rejected = book.apply(&create(
        1,
        "2026-01-01",
        aid(1),
        draft("Staré podiely", AccountType::Shares, eur(), 1_000, "2026-01-01"),
    ));
    assert!(matches!(
        rejected,
        Err(AccountError::HistoricalTypeNotAllowed { .. })
    ));

    // importná cesta: ten istý draft prejde — hranica je v operácii, nie v dátach
    let next = book
        .apply(&op(
            1,
            "2026-01-01",
            AccountOpKind::ImportAccount {
                account: aid(1),
                draft: draft("Staré podiely", AccountType::Shares, eur(), 1_000, "2026-01-01"),
            },
        ))
        .expect("import historického účtu musí prejsť");
    let account = next.account(aid(1)).expect("importovaný účet existuje");
    assert_eq!(account.account_type(), &AccountType::Shares);

    // deterministická identita typu: kľúč / label / sekcia / ikona
    assert_eq!(AccountType::Shares.key(), "shares");
    assert_eq!(AccountType::Shares.label(), "Podiely");
    assert_eq!(AccountType::Shares.group_title(), "Podiely");
    assert_eq!(AccountType::Shares.icon(), None);
    assert!(!AccountType::Shares.is_credit_like());
    // round-trip text → kľúč → text: rebuild z logu musí dať tú istú skupinu
    let group_key = account.account_type().group_key();
    assert_eq!(group_key, GroupKey::Builtin("shares".into()));
    let text = group_key.to_text();
    assert_eq!(text, "builtin:shares");
    assert_eq!(GroupKey::from_text(&text), Some(group_key.clone()));
    assert_eq!(group_key.to_text(), text);

    // import akceptuje aj bežné typy — mení pôvod dát, nie ich kvalitu
    let both = next
        .apply(&op(
            2,
            "2026-01-01",
            AccountOpKind::ImportAccount {
                account: aid(2),
                draft: draft("Normálny", AccountType::Checking, eur(), 0, "2026-01-01"),
            },
        ))
        .expect("import bežného typu");
    assert_eq!(
        both.account(aid(2)).unwrap().account_type(),
        &AccountType::Checking
    );
    // duplicitné ID zamietne aj import — ID nesie operácia, doména ho
    // nenahradzuje (rovnaká invarianta ako pri CreateAccount)
    let dup = both.apply(&op(
        3,
        "2026-01-01",
        AccountOpKind::ImportAccount {
            account: aid(2),
            draft: draft("Iný", AccountType::Cash, eur(), 0, "2026-01-01"),
        },
    ));
    assert_eq!(
        dup.unwrap_err(),
        AccountError::AccountIdTaken {
            book: BOOK,
            account: aid(2),
        }
    );
    // duplicitný názov zamietne aj import — unikátnosť neobchádza ani import
    let dup_name = both.apply(&op(
        4,
        "2026-01-01",
        AccountOpKind::ImportAccount {
            account: aid(3),
            draft: draft("  normálny ", AccountType::Cash, eur(), 0, "2026-01-01"),
        },
    ));
    assert_eq!(
        dup_name.unwrap_err(),
        AccountError::DuplicateName {
            book: BOOK,
            name: "normálny".into(),
            existing: aid(2),
        }
    );
}

#[test]
fn imported_shares_behaves_like_other_types_for_immutability() {
    let mut book = AccountBook::new(BOOK, eur());
    book = book
        .apply(&op(
            1,
            "2026-01-01",
            AccountOpKind::ImportAccount {
                account: aid(1),
                draft: draft("Podiely 2019", AccountType::Shares, eur(), 0, "2026-01-01"),
            },
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft("Bežný", AccountType::Checking, eur(), 0, "2026-01-01"),
        ))
        .unwrap();

    // historický typ sa nedá „dosadiť“ ani mutáciou: dostaneme TypeImmutable
    // (nemennosť typu platí pre všetky typy rovnako), nie tichý súhlas
    let err = book
        .apply(&op(
            3,
            "2026-02-01",
            AccountOpKind::ChangeAccountType {
                account: aid(2),
                to: AccountType::Shares,
            },
        ))
        .expect_err("typ je nemenný aj smerom k historickému typu");
    assert_eq!(
        err,
        AccountError::TypeImmutable {
            account: AccountId(2),
            current: "checking".into(),
            requested: "shares".into(),
        }
    );

    // rovnaký (aj historický) typ späť cez patch = no-op — round-trip M1
    let same = book
        .apply(&op(
            4,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(1),
                patch: AccountPatch {
                    account_type: Some(AccountType::Shares),
                    favorite: Some(true),
                    ..Default::default()
                },
            },
        ))
        .expect("rovnaký historický typ späť je no-op");
    assert!(same.account(aid(1)).unwrap().favorite);
    assert_eq!(same.account(aid(1)).unwrap().account_type(), &AccountType::Shares);
}

// ---------------------------------------------------------------------------
// 2. Názov je unikátny v rámci knihy
// ---------------------------------------------------------------------------

#[test]
fn duplicate_name_in_same_book_is_rejected() {
    let book = book_with_eur_account(10_000);
    let err = book
        .apply(&create(
            2,
            "2026-02-01",
            aid(2),
            draft("Hlavný", AccountType::Cash, eur(), 0, "2026-01-01"),
        ))
        .expect_err("duplicitný názov v tej istej knihe musí byť chyba");
    assert_eq!(
        err,
        AccountError::DuplicateName {
            book: BookId(1),
            name: "Hlavný".into(),
            existing: AccountId(1),
        }
    );
    assert_eq!(book.account_count(), 1, "zamietnutá operácia nič nezmenila");
}

#[test]
fn duplicate_name_is_matched_case_and_whitespace_insensitively() {
    let book = book_with_eur_account(10_000);
    let variants = ["  hlavný  ", "HLAVNÝ", "Hlavný ", "hLaVnÝ"];
    for variant in variants {
        let err = book
            .apply(&create(
                2,
                "2026-02-01",
                aid(2),
                draft(variant, AccountType::Cash, eur(), 0, "2026-01-01"),
            ))
            .expect_err("{variant} je tá istá unikátnosť");
        assert!(
            matches!(err, AccountError::DuplicateName { .. }),
            "nečakaná chyba pre {variant:?}: {err:?}"
        );
    }
}

#[test]
fn same_name_in_a_different_book_is_allowed() {
    // Index unikátnosti patrí knihe — dva účty s rovnakým názvom v dvoch
    // knihách sú úplne legálne.
    let a = AccountBook::new(BookId(1), eur()).apply(&AccountOp::new(
        OpEnvelope::new(1, d("2026-01-01"), BookId(1)),
        AccountOpKind::CreateAccount {
            account: aid(1),
            draft: draft("Bežný", AccountType::Checking, eur(), 0, "2026-01-01"),
        },
    ));
    let b = AccountBook::new(BookId(2), czk()).apply(&AccountOp::new(
        OpEnvelope::new(1, d("2026-01-01"), BookId(2)),
        AccountOpKind::CreateAccount {
            account: aid(1),
            draft: draft("Bežný", AccountType::Checking, czk(), 0, "2026-01-01"),
        },
    ));
    assert!(a.is_ok(), "kniha 1: {a:?}");
    assert!(b.is_ok(), "kniha 2 s rovnakým názvom: {b:?}");
    assert_eq!(a.unwrap().find_by_name("bežný").unwrap().book, BookId(1));
    assert_eq!(b.unwrap().find_by_name("bežný").unwrap().book, BookId(2));
}

#[test]
fn renaming_to_an_existing_name_is_rejected_but_renaming_self_is_fine() {
    let mut book = AccountBook::new(BOOK, eur());
    book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("Prvý", AccountType::Checking, eur(), 0, "2026-01-01"),
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft("Druhý", AccountType::Cash, eur(), 0, "2026-01-01"),
        ))
        .unwrap();

    // premenovanie na cudzie meno = chyba
    let err = book
        .apply(&op(
            3,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(2),
                patch: AccountPatch {
                    name: Field::Set("Prvý".into()),
                    ..Default::default()
                },
            },
        ))
        .expect_err("kolízia názvu");
    assert_eq!(
        err,
        AccountError::DuplicateName {
            book: BookId(1),
            name: "Prvý".into(),
            existing: AccountId(1),
        }
    );

    // premenovanie na vlastné meno = no-op (účet si nesmie prekážať sám)
    let same = book
        .apply(&op(
            3,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(2),
                patch: AccountPatch {
                    name: Field::Set("Druhý".into()),
                    ..Default::default()
                },
            },
        ))
        .expect("vlastný názov nie je kolízia");
    assert_eq!(same.account_count(), 2);
}

#[test]
fn empty_and_control_char_names_are_rejected() {
    let book = AccountBook::new(BOOK, eur());
    assert_eq!(
        book.apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("   ", AccountType::Cash, eur(), 0, "2026-01-01"),
        )),
        Err(AccountError::EmptyName)
    );
    assert_eq!(
        book.apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("Zlý\nnázov", AccountType::Cash, eur(), 0, "2026-01-01"),
        )),
        Err(AccountError::NameControlChars)
    );
}

// ---------------------------------------------------------------------------
// 3. Determinizmus: dva prechody toho istého logu dajú identický výsledok
// ---------------------------------------------------------------------------

/// Log, ktorý obsahuje každý druh operácie, čo F18c pozná.
fn sample_log() -> Vec<AccountOp> {
    let credit = CreditLine {
        limit: Some(eur_money(50_000)),
        minimum_balance: Some(eur_money(-50_000)),
        interest_rate: Some(dec!(4.5)),
        due_date: Some(d("2026-12-31")),
        minimum_payment: Some(eur_money(5_000)),
    };

    let mut card = draft(
        "Karta",
        AccountType::CreditCard,
        eur(),
        0,
        "2026-01-05",
    );
    card.credit = credit;
    card.number = Some("4242 4242".into());
    card.favorite = true;
    card.institution = Some("Banka".into());
    card.website = Some("https://bank.example".into());
    card.contact = Some("info@bank.example".into());
    card.notes = Some("poznámka".into());
    card.icon = Some("card".into());

    vec![
        create(
            1,
            "2026-01-01",
            aid(1),
            draft("Hlavný", AccountType::Checking, eur(), 10_000, "2026-01-01"),
        ),
        create(10, "2026-01-05", aid(2), card),
        create(
            20,
            "2026-01-06",
            aid(3),
            draft(
                "Vklad",
                AccountType::Custom(CustomAccountType::new("Termín", "Vklady", None).unwrap()),
                czk(),
                500_000,
                "2026-01-06",
            ),
        ),
        op(
            30,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(1),
                patch: AccountPatch {
                    favorite: Some(true),
                    notes: Field::Set("upravené".into()),
                    ..Default::default()
                },
            },
        ),
        op(
            40,
            "2026-02-02",
            AccountOpKind::SetCredentials {
                account: aid(1),
                input: CredentialsInput::Ciphertext("ZmVhcmVkLWNpcGhlcnRleHQ=".into()),
                actor: AccountRole::Owner,
            },
        ),
        op(
            50,
            "2026-02-03",
            AccountOpKind::SetStatementLock {
                account: aid(1),
                lock: StatementLock {
                    from: d("2026-01-31"),
                },
            },
        ),
        op(60, "2026-02-04", AccountOpKind::CloseAccount { account: aid(3) }),
        op(
            70,
            "2026-02-05",
            AccountOpKind::SetNavigator {
                settings: NavigatorSettings {
                    hide_closed: true,
                    group_order: vec!["builtin:checking".into()],
                    account_order: vec![aid(2), aid(1)],
                    ..Default::default()
                },
            },
        ),
    ]
}

#[test]
fn two_passes_over_same_log_are_identical() {
    let log = sample_log();
    let base = AccountBook::new(BOOK, eur());

    // prvý prechod
    let first = base.apply_all(&log).expect("log 1");
    // druhý prechod, nezávisle, nad equally fresh knihou
    let second = AccountBook::new(BOOK, eur())
        .apply_all(&log)
        .expect("log 2");

    assert_eq!(first, second, "dva prechody musia dať identickú knihu");
    // identita nie len cez PartialEq — aj binárny výpis je rovnaký
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
    // poradie účtov je deterministické (poradie vkladania, nie hash-mapa)
    let ids_of_first: Vec<AccountId> = first.accounts().iter().map(|a| a.id).collect();
    let ids_of_second: Vec<AccountId> = second.accounts().iter().map(|a| a.id).collect();
    assert_eq!(ids_of_first, ids_of_second);
    assert_eq!(ids_of_first, vec![aid(1), aid(2), aid(3)]);
}

#[test]
fn navigator_of_two_independent_passes_is_identical() {
    let log = sample_log();
    let first = AccountBook::new(BOOK, eur()).apply_all(&log).unwrap();
    let second = AccountBook::new(BOOK, eur()).apply_all(&log).unwrap();

    let postings: [AccountPostings; 0] = [];
    let rates: [RateRecord; 0] = [];
    // Skip: log obsahuje účet v CZK a žiadne kurzy — Strict by zlyhal,
    // ale determinizmus sa testuje aj bez nich.
    let query = NavigatorQuery {
        rate_policy: RatePolicy::Skip,
        ..NavigatorQuery::new(d("2026-06-01"))
    };

    let n1 = build_navigator(&first, &postings, &rates, &query).unwrap();
    let n2 = build_navigator(&second, &postings, &rates, &query).unwrap();
    assert_eq!(n1, n2);
    assert_eq!(n1.to_string(), n2.to_string());
}

#[test]
fn no_system_clock_is_used_dates_come_from_the_operation() {
    // Dátum vzniku aj poslednej zmeny priniesla operácia.
    let book = book_with_eur_account(10_000);
    let account = book.account(aid(1)).unwrap();
    assert_eq!(account.created_at, d("2026-01-01"));
    assert_eq!(account.updated_at, d("2026-01-01"));

    let next = book
        .apply(&op(
            2,
            "2026-07-07",
            AccountOpKind::UpdateAccount {
                account: aid(1),
                patch: AccountPatch {
                    favorite: Some(true),
                    ..Default::default()
                },
            },
        ))
        .unwrap();
    let updated = next.account(aid(1)).unwrap();
    assert_eq!(updated.updated_at, d("2026-07-07"));
    assert_eq!(updated.created_at, d("2026-01-01"), "vznik sa neprepisuje");
}

#[test]
fn op_ids_must_strictly_increase_so_replay_cannot_depend_on_arrival_order() {
    let book = book_with_eur_account(10_000);
    let err = book
        .apply(&op(
            1,
            "2026-02-01",
            AccountOpKind::CloseAccount { account: aid(1) },
        ))
        .expect_err("op_id 1 už bol použitý");
    assert_eq!(
        err,
        AccountError::NonMonotonicOp {
            previous: 1,
            got: 1
        }
    );
    assert_eq!(
        book.apply(&op(
            0,
            "2026-02-01",
            AccountOpKind::CloseAccount { account: aid(1) }
        ))
        .expect_err("klesajúce id"),
        AccountError::NonMonotonicOp {
            previous: 1,
            got: 0
        }
    );
}

#[test]
fn apply_all_reports_which_operation_failed() {
    let mut log = sample_log();
    log.push(op(
        80,
        "2026-03-01",
        AccountOpKind::ChangeAccountType {
            account: aid(1),
            to: AccountType::Cash,
        },
    ));
    let err = AccountBook::new(BOOK, eur())
        .apply_all(&log)
        .expect_err("posledná operácia mení typ");
    assert_eq!(err.index, 8);
    assert_eq!(err.op_id, 80);
    assert_eq!(
        err.error,
        AccountError::TypeImmutable {
            account: AccountId(1),
            current: "checking".into(),
            requested: "cash".into(),
        }
    );
}

#[test]
fn operation_targeting_another_book_is_rejected() {
    let book = book_with_eur_account(10_000);
    let foreign = AccountOp::new(
        OpEnvelope::new(2, d("2026-02-01"), BookId(99)),
        AccountOpKind::CloseAccount { account: aid(1) },
    );
    assert_eq!(
        book.apply(&foreign),
        Err(AccountError::BookMismatch {
            expected: BookId(1),
            got: BookId(99)
        })
    );
}

// ---------------------------------------------------------------------------
// 4. Zostatky: aktuálny / odsúhlasený / k dátumu / s a bez budúcich + void, kôš
// ---------------------------------------------------------------------------

/// Sada položiek, ktorá rozlíši všetky štyri varianty + void + kôš + budúce.
///
/// `Posting` je tu **čítací pohľad** — F18c s ním nič nezapisuje.
fn fixture_postings() -> Vec<Posting> {
    vec![
        Posting {
            tx: tx(1),
            date: d("2026-02-01"),
            amount: eur_money(5_000),
            state: PostingState::Active,
            future: false,
            reconciled: true,
        },
        Posting {
            tx: tx(2),
            date: d("2026-03-01"),
            amount: eur_money(-2_000),
            state: PostingState::Active,
            future: false,
            reconciled: false,
        },
        Posting {
            tx: tx(3),
            date: d("2026-03-05"),
            amount: eur_money(99_900),
            state: PostingState::Void, // nikdy nevstúpi do zostatku
            future: false,
            reconciled: true,
        },
        Posting {
            tx: tx(4),
            date: d("2026-03-10"),
            amount: eur_money(7_000),
            state: PostingState::Trashed {
                trashed_on: d("2026-04-01"),
            },
            future: false,
            reconciled: true,
        },
        Posting {
            tx: tx(5),
            date: d("2026-05-01"),
            amount: eur_money(3_000),
            state: PostingState::Active,
            future: true, // plánovaná, ešte nezaúčtovaná
            reconciled: false,
        },
        Posting {
            tx: tx(6),
            date: d("2026-06-15"),
            amount: eur_money(1_100),
            state: PostingState::Active,
            future: false,
            reconciled: false,
        },
    ]
}

#[test]
fn balances_current_reconciled_as_of_with_and_without_future() {
    let book = book_with_eur_account(10_000);
    let account = book.account(aid(1)).unwrap();
    let postings = fixture_postings();

    let all = balances(account, &postings, Some(d("2026-03-31"))).unwrap();

    // aktuálny: initial 100 + 50 − 20 + 11 (void mimo, kôš mimo, future mimo)
    assert_eq!(all.current, eur_money(14_100));
    // odsúhlasený: initial 100 + 50 (odsúhlasený kôš je aktuálne mimo)
    assert_eq!(all.reconciled, eur_money(15_000));
    assert_eq!(all.unreconciled, eur_money(-900));
    // s budúcimi / bez budúcich
    assert_eq!(all.without_future, eur_money(14_100));
    assert_eq!(all.with_future, eur_money(17_100));
    // k dátumu 2026-03-31: kôš je ešte vnútri (odložený až 2026-04-01)
    assert_eq!(all.as_of, Some(eur_money(20_000)));

    assert_eq!(all.counts.total, 6);
    assert_eq!(all.counts.active, 4);
    assert_eq!(all.counts.void, 1);
    assert_eq!(all.counts.trashed, 1);
    assert_eq!(all.counts.future, 1);
    // Surový súčet príznakov celého pohľadu: 3 položky majú reconciled=true
    // (aj void P3), hoci do zostatku ich vstúpili len dve. Počty nie sú
    // „počet položiek, ktoré tvorili zostatok“ — to je zámer, viz PostingCounts.
    assert_eq!(all.counts.reconciled, 3);
}

#[test]
fn void_never_enters_any_balance() {
    let book = book_with_eur_account(0);
    let account = book.account(aid(1)).unwrap();
    let postings = vec![Posting {
        tx: tx(1),
        date: d("2026-02-01"),
        amount: eur_money(99_900),
        state: PostingState::Void,
        future: false,
        reconciled: true,
    }];
    assert_eq!(balances(account, &postings, None).unwrap().current, eur_money(0));
    assert_eq!(
        balances(account, &postings, None).unwrap().reconciled,
        eur_money(0)
    );
    assert_eq!(
        balances(account, &postings, Some(d("2026-02-01")))
            .unwrap()
            .as_of,
        Some(eur_money(0))
    );
    assert_eq!(
        balances(account, &postings, None).unwrap().with_future,
        eur_money(0)
    );
}

#[test]
fn trashed_differs_from_void_by_history_and_from_future_by_inclusion() {
    // Kľúčový test: void, kôš a budúca transakcia sa v zostatku správajú
    // ROZDIELNE — tri rôzne čísla z tej istej sady položiek.
    let book = book_with_eur_account(0);
    let account = book.account(aid(1)).unwrap();
    let postings = vec![
        Posting {
            tx: tx(1),
            date: d("2026-02-01"),
            amount: eur_money(10_000),
            state: PostingState::Void,
            future: false,
            reconciled: false,
        },
        Posting {
            tx: tx(2),
            date: d("2026-02-02"),
            amount: eur_money(20_000),
            state: PostingState::Trashed {
                trashed_on: d("2026-03-01"),
            },
            future: false,
            reconciled: false,
        },
        Posting {
            tx: tx(3),
            date: d("2026-02-03"),
            amount: eur_money(30_000),
            state: PostingState::Active,
            future: true,
            reconciled: false,
        },
    ];

    // void: nikde; kôš: v aktuálnom nie; budúca: v aktuálnom nie
    let current = balances(account, &postings, None).unwrap().current;
    assert_eq!(current, eur_money(0), "void + kôš + budúca = 0");

    // kôš: historický zostatok PRED odložením ho ešte obsahuje
    let before_trash = balances(account, &postings, Some(d("2026-02-15")))
        .unwrap()
        .as_of
        .unwrap();
    assert_eq!(before_trash, eur_money(20_000), "kôš je pred 2026-03-01 vnútri");

    // kôš: PO odložení už mimo
    let after_trash = balances(account, &postings, Some(d("2026-03-15")))
        .unwrap()
        .as_of
        .unwrap();
    assert_eq!(after_trash, eur_money(0), "kôš je po 2026-03-01 mimo");

    // budúca: s budúcimi áno
    let with_future = balances(account, &postings, None).unwrap().with_future;
    assert_eq!(with_future, eur_money(30_000));

    // tri rôzne hodnoty — dôkaz, že sa správajú rozdielne
    assert_ne!(current, before_trash);
    assert_ne!(before_trash, with_future);
    assert_ne!(current, with_future);
}

#[test]
fn future_by_date_is_excluded_from_as_of_balance() {
    let book = book_with_eur_account(0);
    let account = book.account(aid(1)).unwrap();
    let postings = vec![Posting::active(tx(1), d("2026-06-15"), eur_money(4_200))];
    // k dátumu pred transakciou
    assert_eq!(
        finance::balance_as_of(account, &postings, d("2026-06-01")).unwrap(),
        eur_money(0)
    );
    // k dátumu po nej
    assert_eq!(
        finance::balance_as_of(account, &postings, d("2026-06-30")).unwrap(),
        eur_money(4_200)
    );
}

#[test]
fn initial_balance_is_excluded_before_its_date() {
    let book = AccountBook::new(BOOK, eur());
    let book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("Skorý", AccountType::Cash, eur(), 50_000, "2026-03-01"),
        ))
        .unwrap();
    let account = book.account(aid(1)).unwrap();
    assert_eq!(
        finance::balance_as_of(account, &[], d("2026-02-28")).unwrap(),
        eur_money(0),
        "počiatočný zostatok k dátumu pred svojim dátumom nepatrí"
    );
    assert_eq!(
        finance::balance_as_of(account, &[], d("2026-03-01")).unwrap(),
        eur_money(50_000)
    );
}

#[test]
fn posting_in_foreign_currency_is_rejected_not_silently_converted() {
    let book = book_with_eur_account(10_000);
    let account = book.account(aid(1)).unwrap();
    let postings = vec![Posting::active(tx(1), d("2026-02-01"), Money::new(50, czk()))];
    let err = balances(account, &postings, None).expect_err("cudzí mena musí byť chyba");
    assert_eq!(
        err,
        AccountError::FieldCurrencyMismatch {
            account: AccountId(1),
            field: "posting_amount",
            expected: "EUR".into(),
            got: "CZK".into(),
        }
    );
}

// ---------------------------------------------------------------------------
// 5. Skupinové súčty v základnej mene: Σ round ≠ round Σ
// ---------------------------------------------------------------------------

#[test]
fn group_total_rounds_once_at_the_end_and_differs_from_sum_of_rounded_rows() {
    // Dva EUR účty po 1,01 EUR, základná mena JPY (škála 0), kurz 0,4.
    // Riadok: 1,01 × 0,4 = 0,404 → raz zaokrúhlené na 0 miest = 0 JPY.
    // Skupina: 0,404 + 0,404 = 0,808 → raz zaokrúhlené na konci = 1 JPY.
    // Znenie testu je zámerne otvorené: tieto dve čísla sa NEROVNAJÚ.
    let mut book = AccountBook::new(BOOK, jpy());
    book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("Prvý", AccountType::Checking, eur(), 101, "2026-01-01"),
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft("Druhý", AccountType::Checking, eur(), 101, "2026-01-01"),
        ))
        .unwrap();

    let pair = CurrencyPair::new(eur(), jpy()).unwrap();
    let rates = vec![RateRecord::new(pair, d("2026-01-01"), dec!(0.4)).unwrap()];
    let postings = [
        AccountPostings {
            account: aid(1),
            postings: &[],
        },
        AccountPostings {
            account: aid(2),
            postings: &[],
        },
    ];

    let nav = build_navigator(&book, &postings, &rates, &NavigatorQuery::new(d("2026-06-01")))
        .expect("navigátor");
    assert_eq!(nav.groups.len(), 1, "oba účty sú v jednej skupine checking");

    let checking = &nav.groups[0];
    assert_eq!(checking.key, GroupKey::Builtin("checking".into()));
    assert_eq!(checking.items.len(), 2);
    // riadky: každý 0 JPY
    let rows: Vec<Money> = checking
        .items
        .iter()
        .map(|i| i.balance_base.clone().unwrap())
        .collect();
    assert_eq!(rows, vec![Money::new(0, jpy()), Money::new(0, jpy())]);
    // oficiálny súčet skupiny: 1 JPY
    assert_eq!(checking.total_base, Money::new(1, jpy()));
    assert_eq!(checking.sum_of_rounded_conversions, Money::new(0, jpy()));
    // TVRDENIE: súčet zaokrúhlených prevodov sa nerovná zaokrúhlenému súčtu
    assert_ne!(
        checking.total_base, checking.sum_of_rounded_conversions,
        "zaokrúhlenie raz na konci MUSÍ dať iné číslo ako súčet zaokrúhlených riadkov"
    );
}

#[test]
fn same_currency_group_sum_is_exact_and_matches_rows() {
    // Bez prevodu nie je žiadne zaokrúhlenie — obe sumy sa rovnajú.
    let mut book = AccountBook::new(BOOK, eur());
    for (index, name) in ["A", "B", "C"].iter().enumerate() {
        book = book
            .apply(&create(
                index as u64 + 1,
                "2026-01-01",
                aid(index as u64 + 1),
                draft(name, AccountType::Checking, eur(), 111, "2026-01-01"),
            ))
            .unwrap();
    }
    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
        AccountPostings { account: aid(3), postings: &[] },
    ];
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    let group = &nav.groups[0];
    assert_eq!(group.total_base, eur_money(333));
    assert_eq!(group.sum_of_rounded_conversions, eur_money(333));
    assert_eq!(nav.grand_total().unwrap(), eur_money(333));
}

#[test]
fn navigator_groups_by_type_and_by_custom_section() {
    let mut book = AccountBook::new(BOOK, eur());
    book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft(
                "Bitcoin",
                AccountType::Custom(CustomAccountType::new("Bitcoin", "Krypto", None).unwrap()),
                eur(),
                10,
                "2026-01-01",
            ),
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft(
                "Akcie",
                AccountType::Custom(CustomAccountType::new("Akcie", "Krypto", None).unwrap()),
                eur(),
                20,
                "2026-01-01",
            ),
        ))
        .unwrap();
    book = book
        .apply(&create(
            3,
            "2026-01-01",
            aid(3),
            draft("Hotovosť", AccountType::Cash, eur(), 5, "2026-01-01"),
        ))
        .unwrap();

    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
        AccountPostings { account: aid(3), postings: &[] },
    ];
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    assert_eq!(nav.groups.len(), 2, "dva vlastné typy v jednej sekcii = jedna skupina");
    let krypto = nav
        .groups
        .iter()
        .find(|g| g.key == GroupKey::Section("krypto".into()))
        .expect("skupina Krypto");
    assert_eq!(krypto.title, "Krypto");
    assert_eq!(krypto.items.len(), 2);
    assert_eq!(krypto.total_base, eur_money(30));
}

#[test]
fn navigator_filters_favorites_and_hides_closed() {
    let mut book = AccountBook::new(BOOK, eur());
    for (index, name) in ["A", "B", "C"].iter().enumerate() {
        let mut dr = draft(name, AccountType::Checking, eur(), 100, "2026-01-01");
        dr.favorite = *name == "B";
        book = book
            .apply(&create(
                index as u64 + 1,
                "2026-01-01",
                aid(index as u64 + 1),
                dr,
            ))
            .unwrap();
    }
    book = book
        .apply(&op(
            10,
            "2026-02-01",
            AccountOpKind::CloseAccount { account: aid(3) },
        ))
        .unwrap();

    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
        AccountPostings { account: aid(3), postings: &[] },
    ];

    // len obľúbené
    let query = NavigatorQuery {
        settings: NavigatorSettings {
            favorites_only: true,
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let nav = build_navigator(&book, &postings, &[], &query).unwrap();
    assert_eq!(nav.groups.iter().map(|g| g.items.len()).sum::<usize>(), 1);
    assert_eq!(nav.groups[0].items[0].account_id, aid(2));

    // skryť zatvorené
    let query = NavigatorQuery {
        settings: NavigatorSettings {
            hide_closed: true,
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let nav = build_navigator(&book, &postings, &[], &query).unwrap();
    let ids: Vec<AccountId> = nav.groups[0].items.iter().map(|i| i.account_id).collect();
    assert_eq!(ids, vec![aid(1), aid(2)]);

    // bez filtra: zatvorený je vnútri a má status Closed
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    assert_eq!(nav.groups[0].items.len(), 3);
    assert_eq!(
        nav.groups[0]
            .items
            .iter()
            .find(|i| i.account_id == aid(3))
            .unwrap()
            .status,
        AccountStatus::Closed
    );
}

#[test]
fn navigator_honours_custom_order_of_groups_and_accounts() {
    let mut book = AccountBook::new(BOOK, eur());
    // poradie vkladania: A(checking), B(cash), C(checking)
    book = book
        .apply(&create(1, "2026-01-01", aid(1), draft("A", AccountType::Checking, eur(), 1, "2026-01-01")))
        .unwrap();
    book = book
        .apply(&create(2, "2026-01-01", aid(2), draft("B", AccountType::Cash, eur(), 2, "2026-01-01")))
        .unwrap();
    book = book
        .apply(&create(3, "2026-01-01", aid(3), draft("C", AccountType::Checking, eur(), 3, "2026-01-01")))
        .unwrap();

    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
        AccountPostings { account: aid(3), postings: &[] },
    ];

    // bez vlastného poradia: skupiny podľa GroupKey::Ord (cash < checking),
    // vnútri skupiny podľa názvu
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    let keys: Vec<String> = nav.groups.iter().map(|g| g.key.to_text()).collect();
    assert_eq!(keys, vec!["builtin:cash", "builtin:checking"]);
    let checking = &nav.groups[1];
    assert_eq!(
        checking.items.iter().map(|i| i.account_id).collect::<Vec<_>>(),
        vec![aid(1), aid(3)]
    );

    // s vlastným poradím: checking prvá, vnútri C pred A
    let query = NavigatorQuery {
        settings: NavigatorSettings {
            group_order: vec!["builtin:checking".into()],
            account_order: vec![aid(3), aid(1)],
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let nav = build_navigator(&book, &postings, &[], &query).unwrap();
    let keys: Vec<String> = nav.groups.iter().map(|g| g.key.to_text()).collect();
    assert_eq!(keys, vec!["builtin:checking", "builtin:cash"]);
    assert_eq!(
        nav.groups[0].items.iter().map(|i| i.account_id).collect::<Vec<_>>(),
        vec![aid(3), aid(1)]
    );
}

#[test]
fn navigator_reports_collapsed_groups_from_settings() {
    let book = book_with_eur_account(10_000);
    let postings = [AccountPostings { account: aid(1), postings: &[] }];
    let query = NavigatorQuery {
        settings: NavigatorSettings {
            collapsed: vec!["builtin:checking".into()],
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let nav = build_navigator(&book, &postings, &[], &query).unwrap();
    assert!(!nav.groups[0].expanded);
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    assert!(nav.groups[0].expanded);
}

// ---------------------------------------------------------------------------
// 6b. Vlastné názvy sekcií (doc 1018 §2.3, M) + historický typ v navigátore
// ---------------------------------------------------------------------------

#[test]
fn navigator_uses_custom_section_labels_and_falls_back_to_default() {
    let mut book = AccountBook::new(BOOK, eur());
    book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("A", AccountType::Checking, eur(), 100, "2026-01-01"),
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft("B", AccountType::Cash, eur(), 200, "2026-01-01"),
        ))
        .unwrap();
    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
    ];

    // bez vlastných názvov: výchozí tituly (label typu)
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    let titles: Vec<String> = nav.groups.iter().map(|g| g.title.clone()).collect();
    assert_eq!(titles, vec!["Hotovosť", "Bežný"]);

    // cash prepísaný, checking bez záznamu ostáva na výchozom názve
    let query = NavigatorQuery {
        settings: NavigatorSettings {
            section_labels: labels(&[("builtin:cash", "Moja hotovosť")]),
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let nav = build_navigator(&book, &postings, &[], &query).unwrap();
    assert_eq!(nav.groups[0].title, "Moja hotovosť");
    assert_eq!(
        nav.groups[1].title, "Bežný",
        "sekcia bez vlastného názvu používa výchozí názov"
    );
    // titul je prepis, nie identita: kľúče ostávajú kanonické
    let keys: Vec<String> = nav.groups.iter().map(|g| g.key.to_text()).collect();
    assert_eq!(keys, vec!["builtin:cash", "builtin:checking"]);
}

#[test]
fn custom_section_labels_do_not_change_group_order() {
    let mut book = AccountBook::new(BOOK, eur());
    book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("A", AccountType::Checking, eur(), 1, "2026-01-01"),
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft("B", AccountType::Cash, eur(), 2, "2026-01-01"),
        ))
        .unwrap();
    book = book
        .apply(&create(
            3,
            "2026-01-01",
            aid(3),
            draft(
                "C",
                AccountType::Custom(CustomAccountType::new("Vklad", "Vklady", None).unwrap()),
                eur(),
                3,
                "2026-01-01",
            ),
        ))
        .unwrap();
    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
        AccountPostings { account: aid(3), postings: &[] },
    ];

    let plain =
        build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    // labels zadané v inom poradí, než aké sú skupiny — poradie skupín
    // musí ostať identické s behom bez labels
    let labeled_query = NavigatorQuery {
        settings: NavigatorSettings {
            section_labels: labels(&[
                ("section:vklady", "Moje vklady"),
                ("builtin:checking", "Účty"),
                ("builtin:cash", "Kasou"),
            ]),
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let labeled = build_navigator(&book, &postings, &[], &labeled_query).unwrap();
    let a: Vec<String> = plain.groups.iter().map(|g| g.key.to_text()).collect();
    let b: Vec<String> = labeled.groups.iter().map(|g| g.key.to_text()).collect();
    assert_eq!(a, b, "poradie skupín nesmie závisieť od vlastných názvov");
    // titul patrí ku kľúču, nie susedovi
    for (plain_group, labeled_group) in plain.groups.iter().zip(labeled.groups.iter()) {
        assert_eq!(plain_group.key, labeled_group.key);
        let expected = labeled_query
            .settings
            .section_labels
            .get(&plain_group.key.to_text())
            .cloned()
            .unwrap_or_else(|| plain_group.title.clone());
        assert_eq!(labeled_group.title, expected);
    }
}

#[test]
fn set_navigator_rejects_invalid_section_labels() {
    let book = book_with_eur_account(10_000);
    let long = "a".repeat(101);
    let cases: Vec<(NavigatorSettings, AccountError)> = vec![
        (
            NavigatorSettings {
                section_labels: labels(&[("builtin:checking", "")]),
                ..Default::default()
            },
            AccountError::SectionLabelEmpty {
                group: "builtin:checking".into(),
            },
        ),
        (
            NavigatorSettings {
                section_labels: labels(&[("builtin:checking", "   ")]),
                ..Default::default()
            },
            AccountError::SectionLabelEmpty {
                group: "builtin:checking".into(),
            },
        ),
        (
            NavigatorSettings {
                section_labels: labels(&[("blabota", "Hocijaká")]),
                ..Default::default()
            },
            AccountError::UnknownGroupKey {
                text: "blabota".into(),
            },
        ),
        (
            NavigatorSettings {
                section_labels: labels(&[("builtin:checking", "riadok\nnový")]),
                ..Default::default()
            },
            AccountError::FieldControlChars {
                field: "section_label",
            },
        ),
        (
            NavigatorSettings {
                section_labels: labels(&[("builtin:checking", long.as_str())]),
                ..Default::default()
            },
            AccountError::FieldTooLong {
                field: "section_label",
                got: 101,
                max: 100,
            },
        ),
    ];
    for (settings, expected) in cases {
        let err = book
            .apply(&op(
                2,
                "2026-02-01",
                AccountOpKind::SetNavigator { settings },
            ))
            .expect_err("chybný vlastný názov sekcie musí zlyhať");
        assert_eq!(err, expected);
    }
    // kniha s chybnými nastaveniami nebola menená — apply je čistá funkcia
    assert_eq!(book.navigator, NavigatorSettings::default());

    // label pre skupinu, ktorá v knihe zatiaľ nie je, je v poriadku:
    // sekciu možno pomenovať skôr, než sa do nej presunú účty
    let ok = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetNavigator {
                settings: NavigatorSettings {
                    section_labels: labels(&[("section:neexistuje", "Vopri pripravená")]),
                    ..Default::default()
                },
            },
        ))
        .expect("label pre zatiaľ prázdnu sekciu je platný");
    assert_eq!(
        ok.navigator
            .section_labels
            .get("section:neexistuje")
            .map(String::as_str),
        Some("Vopri pripravená")
    );
}

#[test]
fn navigator_projection_refuses_unvalidated_settings_outside_the_book() {
    // Projekcia nesmie prehliadnuť nastavenie, ktoré neprešlo write-pathom:
    // prázdny label by ticho prepísal názov sekcie.
    let book = book_with_eur_account(10_000);
    let postings = [AccountPostings { account: aid(1), postings: &[] }];
    let query = NavigatorQuery {
        settings: NavigatorSettings {
            section_labels: labels(&[("builtin:checking", "   ")]),
            ..Default::default()
        },
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let err = build_navigator(&book, &postings, &[], &query)
        .expect_err("projekcia nesmie prijať nevalidované nastavenie");
    assert_eq!(
        err,
        finance::NavigatorError::InvalidSettings(AccountError::SectionLabelEmpty {
            group: "builtin:checking".into(),
        })
    );
}

#[test]
fn navigator_groups_imported_shares_under_builtin_shares() {
    let mut book = AccountBook::new(BOOK, eur());
    book = book
        .apply(&op(
            1,
            "2026-01-01",
            AccountOpKind::ImportAccount {
                account: aid(1),
                draft: draft("Staré podiely", AccountType::Shares, eur(), 1_000, "2026-01-01"),
            },
        ))
        .unwrap();
    book = book
        .apply(&create(
            2,
            "2026-01-01",
            aid(2),
            draft("Hotovosť", AccountType::Cash, eur(), 500, "2026-01-01"),
        ))
        .unwrap();
    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
    ];
    let nav = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01"))).unwrap();
    let keys: Vec<String> = nav.groups.iter().map(|g| g.key.to_text()).collect();
    assert_eq!(keys, vec!["builtin:cash", "builtin:shares"]);
    let shares = nav
        .groups
        .iter()
        .find(|g| g.key == GroupKey::Builtin("shares".into()))
        .expect("skupina builtin:shares");
    assert_eq!(shares.title, "Podiely");
    assert_eq!(shares.total_base, eur_money(1_000));
}

#[test]
fn log_with_imported_shares_and_section_labels_replays_identically() {
    // Determinizmus rebuildu: import + vlastné názvy nesmú spôsobiť,
    // aby dva prechody toho istého logu dali rôzny výsledok.
    let ops = vec![
        op(
            1,
            "2026-01-01",
            AccountOpKind::ImportAccount {
                account: aid(1),
                draft: draft("Staré podiely", AccountType::Shares, eur(), 1_000, "2026-01-01"),
            },
        ),
        create(
            2,
            "2026-01-01",
            aid(2),
            draft("Hlavný", AccountType::Checking, eur(), 10_000, "2026-01-01"),
        ),
        op(
            3,
            "2026-02-01",
            AccountOpKind::SetNavigator {
                settings: NavigatorSettings {
                    section_labels: labels(&[("builtin:shares", "Historické podiely")]),
                    ..Default::default()
                },
            },
        ),
    ];
    let first = AccountBook::new(BOOK, eur()).apply_all(&ops).expect("prechod 1");
    let second = AccountBook::new(BOOK, eur())
        .apply_all(&ops)
        .expect("prechod 2");
    assert_eq!(
        first, second,
        "dva prechody logu s importom a labelmi musia dať identickú knihu"
    );
    let postings = [
        AccountPostings { account: aid(1), postings: &[] },
        AccountPostings { account: aid(2), postings: &[] },
    ];
    let query = NavigatorQuery {
        settings: first.navigator.clone(),
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let n1 = build_navigator(&first, &postings, &[], &query).unwrap();
    let n2 = build_navigator(&second, &postings, &[], &query).unwrap();
    assert_eq!(n1, n2, "rebuild z logu musí dať identický navigátor aj s vlastnými názvami");
    let shares = n1
        .groups
        .iter()
        .find(|g| g.key == GroupKey::Builtin("shares".into()))
        .unwrap();
    assert_eq!(shares.title, "Historické podiely");
    assert_eq!(shares.total_base, eur_money(1_000));
}

#[test]
fn navigator_missing_rate_is_strict_by_default_and_skips_on_request() {
    let mut book = AccountBook::new(BOOK, czk());
    book = book
        .apply(&create(
            1,
            "2026-01-01",
            aid(1),
            draft("EUR účet", AccountType::Checking, eur(), 10_000, "2026-01-01"),
        ))
        .unwrap();
    let postings = [AccountPostings { account: aid(1), postings: &[] }];

    let err = build_navigator(&book, &postings, &[], &NavigatorQuery::new(d("2026-06-01")))
        .expect_err("bez kurzu a s Strict politikou to musí zlyhať");
    assert_eq!(
        err,
        finance::NavigatorError::MissingRate {
            account: AccountId(1),
            pair: "EUR/CZK".into(),
            as_of: d("2026-06-01"),
        }
    );

    let query = NavigatorQuery {
        rate_policy: RatePolicy::Skip,
        ..NavigatorQuery::new(d("2026-06-01"))
    };
    let nav = build_navigator(&book, &postings, &[], &query).unwrap();
    assert_eq!(nav.groups[0].excluded, vec![aid(1)]);
    assert_eq!(nav.groups[0].items[0].balance_base, None);
    assert_eq!(nav.groups[0].total_base, Money::new(0, czk()));
}

#[test]
fn rate_lookup_picks_newest_record_up_to_as_of() {
    let pair = CurrencyPair::new(eur(), czk()).unwrap();
    let rates = vec![
        RateRecord::new(pair.clone(), d("2026-01-01"), dec!(24.0)).unwrap(),
        RateRecord::new(pair.clone(), d("2026-03-01"), dec!(25.5)).unwrap(),
        RateRecord::new(pair, d("2026-06-01"), dec!(27.0)).unwrap(),
    ];
    assert_eq!(
        finance::rate_for(&rates, &eur(), &czk(), d("2026-02-01")),
        Ok(Some(dec!(24.0)))
    );
    assert_eq!(
        finance::rate_for(&rates, &eur(), &czk(), d("2026-04-01")),
        Ok(Some(dec!(25.5)))
    );
    // žiadny kurz k dátumu pred prvým záznamom
    assert_eq!(
        finance::rate_for(&rates, &eur(), &czk(), d("2025-12-31")),
        Ok(None)
    );
}

#[test]
fn ambiguous_rate_for_one_date_is_an_error_not_a_silent_pick() {
    let pair = CurrencyPair::new(eur(), czk()).unwrap();
    let rates = vec![
        RateRecord::new(pair.clone(), d("2026-01-01"), dec!(24.0)).unwrap(),
        RateRecord::new(pair, d("2026-01-01"), dec!(25.0)).unwrap(),
    ];
    assert_eq!(
        finance::rate_for(&rates, &eur(), &czk(), d("2026-02-01")),
        Err(finance::NavigatorError::AmbiguousRate {
            pair: "EUR/CZK".into(),
            on: d("2026-01-01"),
        })
    );
}

// ---------------------------------------------------------------------------
// 6. Kreditný limit, čerpanie a výstraha pod minimálny zostatok
// ---------------------------------------------------------------------------

fn credit_account_book() -> AccountBook {
    let mut dr = draft(
        "Karta",
        AccountType::CreditCard,
        eur(),
        0,
        "2026-01-01",
    );
    dr.credit = CreditLine {
        limit: Some(eur_money(50_000)),
        minimum_balance: Some(eur_money(-50_000)),
        interest_rate: Some(dec!(4.5)),
        due_date: Some(d("2026-12-31")),
        minimum_payment: Some(eur_money(5_000)),
    };
    AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .expect("kreditný účet")
}

#[test]
fn utilization_of_drawn_and_undrawn_and_overdrawn_balance() {
    let book = credit_account_book();
    let account = book.account(aid(1)).unwrap();

    // nečerpané
    assert_eq!(
        finance::utilization(account, &eur_money(12_000)).unwrap(),
        Utilization::Ratio(dec!(0))
    );
    // vyčerpané naplno
    assert_eq!(
        finance::utilization(account, &eur_money(-50_000)).unwrap(),
        Utilization::Ratio(dec!(1))
    );
    // prekročené
    let over = finance::utilization(account, &eur_money(-60_000)).unwrap();
    assert_eq!(over, Utilization::Ratio(dec!(1.2)));
    assert!(over.is_over_drawn());
    // polovičné čerpanie
    assert_eq!(
        finance::utilization(account, &eur_money(-25_000)).unwrap(),
        Utilization::Ratio(dec!(0.5))
    );
}

#[test]
fn utilization_zero_limit_is_not_reported_as_zero_ratio() {
    // Hranica: nulový limit. Pomer nie je definovaný — nesmeme zavádzať 0.
    let mut dr = draft("Nula", AccountType::CreditCard, eur(), 0, "2026-01-01");
    dr.credit.limit = Some(eur_money(0));
    let book = AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .unwrap();
    let account = book.account(aid(1)).unwrap();
    assert_eq!(
        finance::utilization(account, &eur_money(-10_000)).unwrap(),
        Utilization::ZeroLimit
    );
    assert_eq!(finance::utilization(account, &eur_money(-10_000)).unwrap().ratio(), None);
}

#[test]
fn utilization_without_limit_is_no_limit() {
    let book = book_with_eur_account(10_000);
    let account = book.account(aid(1)).unwrap();
    assert_eq!(
        finance::utilization(account, &eur_money(-10_000)).unwrap(),
        Utilization::NoLimit
    );
}

#[test]
fn limit_in_other_currency_than_account_is_rejected_at_creation() {
    // Hranica: limit v inej mene než účet.
    let mut dr = draft("Zlá mena", AccountType::CreditCard, eur(), 0, "2026-01-01");
    dr.credit.limit = Some(Money::new(50_000, czk()));
    let err = AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .expect_err("limit v CZK na EUR účte");
    assert_eq!(
        err,
        AccountError::FieldCurrencyMismatch {
            account: AccountId(1),
            field: "credit_limit",
            expected: "EUR".into(),
            got: "CZK".into(),
        }
    );
}

#[test]
fn utilization_rejects_balance_in_foreign_currency() {
    let book = credit_account_book();
    let account = book.account(aid(1)).unwrap();
    assert_eq!(
        finance::utilization(account, &Money::new(-100, czk())),
        Err(AccountError::FieldCurrencyMismatch {
            account: AccountId(1),
            field: "balance",
            expected: "EUR".into(),
            got: "CZK".into(),
        })
    );
}

#[test]
fn negative_credit_limit_and_negative_minimum_payment_are_rejected() {
    let mut dr = draft("Záporný limit", AccountType::CreditCard, eur(), 0, "2026-01-01");
    dr.credit.limit = Some(eur_money(-1));
    assert!(matches!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr.clone())),
        Err(AccountError::NegativeField { field: "credit_limit", .. })
    ));
    dr.credit.limit = Some(eur_money(100));
    dr.credit.minimum_payment = Some(eur_money(-1));
    assert!(matches!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr)),
        Err(AccountError::NegativeField { field: "minimum_payment", .. })
    ));
}

#[test]
fn interest_rate_out_of_range_is_rejected() {
    let mut dr = draft("Úrok", AccountType::Loan, eur(), 0, "2026-01-01");
    dr.credit.interest_rate = Some(dec!(-0.5));
    assert_eq!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr.clone())),
        Err(AccountError::InterestRateOutOfRange { value: dec!(-0.5) })
    );
    dr.credit.interest_rate = Some(dec!(1001));
    assert!(matches!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr)),
        Err(AccountError::InterestRateOutOfRange { .. })
    ));
    // hranica je povolená
    let mut ok = draft("Úrok2", AccountType::Loan, eur(), 0, "2026-01-01");
    ok.credit.interest_rate = Some(dec!(1000));
    assert!(AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), ok)).is_ok());
}

#[test]
fn alert_below_minimum_balance_and_over_credit_limit() {
    let book = credit_account_book();
    let account = book.account(aid(1)).unwrap();

    // v pohode
    assert!(finance::balance_alerts(account, &eur_money(-10_000)).unwrap().is_empty());

    // pod minimálnym zostatkom (min = −500,00)
    let alerts = finance::balance_alerts(account, &eur_money(-50_001)).unwrap();
    assert_eq!(alerts.alert_count(), 2, "pod minimom aj nad limitom");
    let shortfall = alerts.below_minimum.unwrap();
    assert_eq!(shortfall.missing, eur_money(1));
    assert_eq!(shortfall.minimum, eur_money(-50_000));
    let overage = alerts.over_credit_limit.unwrap();
    assert_eq!(overage.over, eur_money(1));

    // presne na hranici = žiadna výstraha
    assert!(finance::balance_alerts(account, &eur_money(-50_000)).unwrap().is_empty());
}

#[test]
fn alert_with_zero_limit_and_negative_balance_is_over_limit() {
    // Hranica: nulový limit + záporný zostatok. Nie je to delenie nulou —
    // zostatok je pod stropom 0, teda prekročenie o celý objem čerpania.
    let mut dr = draft("Nulový limit", AccountType::CreditCard, eur(), 0, "2026-01-01");
    dr.credit.limit = Some(eur_money(0));
    let book = AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr)).unwrap();
    let account = book.account(aid(1)).unwrap();
    let alerts = finance::balance_alerts(account, &eur_money(-25_000)).unwrap();
    let overage = alerts.over_credit_limit.expect("záporný zostatok pri nulovom limite");
    assert_eq!(overage.over, eur_money(25_000));
    // kladný zostatok pri nulovom limite nie je prekročenie
    assert!(finance::balance_alerts(account, &eur_money(1_000)).unwrap().is_empty());
}

#[test]
fn minimum_balance_may_be_negative_but_alerts_are_currency_checked() {
    let book = credit_account_book();
    let account = book.account(aid(1)).unwrap();
    assert_eq!(
        finance::balance_alerts(account, &Money::new(-1, czk())),
        Err(AccountError::FieldCurrencyMismatch {
            account: AccountId(1),
            field: "balance",
            expected: "EUR".into(),
            got: "CZK".into(),
        })
    );
}

// ---------------------------------------------------------------------------
// 7. Mazanie: len bez transakcií
// ---------------------------------------------------------------------------

#[test]
fn deleting_account_with_transactions_is_refused_and_close_is_allowed() {
    let book = book_with_eur_account(10_000);
    let postings = vec![Posting::active(tx(1), d("2026-02-01"), eur_money(1_000))];

    let err = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::DeleteAccount {
                account: aid(1),
                postings: postings.clone(),
            },
        ))
        .expect_err("účet s transakciami sa zmazať nesmie");
    assert_eq!(
        err,
        AccountError::NotEmpty {
            account: AccountId(1),
            postings: 1
        }
    );
    assert_eq!(book.account_count(), 1);

    // zatvoriť áno
    let closed = book
        .apply(&op(2, "2026-02-01", AccountOpKind::CloseAccount { account: aid(1) }))
        .expect("zatvorenie");
    assert!(closed.account(aid(1)).unwrap().is_closed());
    assert_eq!(closed.account_count(), 1, "zatvorený účet zostáva v knihe");
}

#[test]
fn void_and_trashed_postings_still_block_deletion() {
    // Zrušená a odložená transakcia sú transakcie — mazanie zamietnu tiež.
    let book = book_with_eur_account(10_000);
    for state in [
        PostingState::Void,
        PostingState::Trashed {
            trashed_on: d("2026-02-01"),
        },
    ] {
        let postings = vec![Posting {
            tx: tx(1),
            date: d("2026-02-01"),
            amount: eur_money(1_000),
            state,
            future: false,
            reconciled: false,
        }];
        let err = book
            .apply(&op(
                2,
                "2026-02-01",
                AccountOpKind::DeleteAccount {
                    account: aid(1),
                    postings,
                },
            ))
            .expect_err("transakcia bráni mazaniu");
        assert!(
            matches!(err, AccountError::NotEmpty { postings: 1, .. }),
            "nečakaná chyba: {err:?}"
        );
    }
}

#[test]
fn deleting_empty_account_is_allowed_and_frees_the_name() {
    let book = book_with_eur_account(10_000);
    let deleted = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::DeleteAccount {
                account: aid(1),
                postings: vec![],
            },
        ))
        .expect("mazanie bez transakcií");
    assert_eq!(deleted.account_count(), 0);
    assert!(deleted.account(aid(1)).is_none());
    assert!(deleted.find_by_name("Hlavný").is_none());

    // názov je opäť voľný
    let reused = deleted
        .apply(&create(
            3,
            "2026-03-01",
            aid(9),
            draft("Hlavný", AccountType::Cash, eur(), 0, "2026-01-01"),
        ))
        .expect("zmazaný účet uvoľní názov");
    assert_eq!(reused.account_count(), 1);
}

#[test]
fn deleting_unknown_account_is_reported() {
    let book = book_with_eur_account(10_000);
    assert_eq!(
        book.apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::DeleteAccount {
                account: aid(404),
                postings: vec![],
            }
        )),
        Err(AccountError::UnknownAccount {
            book: BookId(1),
            account: AccountId(404)
        })
    );
}

#[test]
fn duplicate_account_id_is_rejected_not_replaced() {
    let book = book_with_eur_account(10_000);
    assert_eq!(
        book.apply(&create(
            2,
            "2026-02-01",
            aid(1),
            draft("Iný", AccountType::Cash, eur(), 0, "2026-01-01"),
        )),
        Err(AccountError::AccountIdTaken {
            book: BookId(1),
            account: AccountId(1)
        })
    );
}

// ---------------------------------------------------------------------------
// 8. Prístupové údaje: pravidlo prístupu a varovanie
// ---------------------------------------------------------------------------

const SECRET: &str = "super-secret-ciphertext-DO-NOT-LOG";

fn book_with_credentials() -> AccountBook {
    let mut dr = draft("Banka", AccountType::Checking, eur(), 10_000, "2026-01-01");
    dr.credentials = Some(CredentialsInput::Ciphertext(SECRET.into()));
    AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .expect("účet s údajmi")
}

#[test]
fn credentials_are_readable_only_by_owner_and_admin() {
    let book = book_with_credentials();
    let account = book.account(aid(1)).unwrap();

    for role in [AccountRole::Owner, AccountRole::Admin] {
        let seen = account.credentials_for(role).expect("právo").expect("údaj");
        assert_eq!(seen.ciphertext(), SECRET);
        assert_eq!(seen.set_at, d("2026-01-01"));
    }
}

#[test]
fn credentials_are_not_readable_by_roles_without_right() {
    let book = book_with_credentials();
    let account = book.account(aid(1)).unwrap();
    for role in [AccountRole::Editor, AccountRole::Viewer] {
        let err = account
            .credentials_for(role)
            .expect_err("rola bez práva nesmie dostať hodnotu");
        assert_eq!(
            err,
            AccountError::CredentialsForbidden {
                account: AccountId(1),
                role
            }
        );
    }
    // právo na čítanie je presne {Owner, Admin}
    assert!(Account::credentials_visible_to(AccountRole::Owner));
    assert!(Account::credentials_visible_to(AccountRole::Admin));
    assert!(!Account::credentials_visible_to(AccountRole::Editor));
    assert!(!Account::credentials_visible_to(AccountRole::Viewer));
}

#[test]
fn credentials_cannot_be_written_by_role_without_right() {
    let book = book_with_credentials();
    let err = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetCredentials {
                account: aid(1),
                input: CredentialsInput::Ciphertext("nové".into()),
                actor: AccountRole::Editor,
            },
        ))
        .expect_err("editor nesmie meniť prístupové údaje");
    assert_eq!(
        err,
        AccountError::CredentialsForbidden {
            account: AccountId(1),
            role: AccountRole::Editor
        }
    );
    // údaj ostal pôvodný
    assert_eq!(
        book.account(aid(1))
            .unwrap()
            .credentials_for(AccountRole::Owner)
            .unwrap()
            .unwrap()
            .ciphertext(),
        SECRET
    );
}

#[test]
fn plaintext_credentials_are_refused_with_the_warning() {
    // Varovanie „neukladaj heslá“ je vynútené chybou, nie komentárom.
    let mut dr = draft("Banka", AccountType::Checking, eur(), 10_000, "2026-01-01");
    dr.credentials = Some(CredentialsInput::Plaintext("heslo123".into()));
    let err = AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .expect_err("plaintext musí byť chyba");
    assert_eq!(err, AccountError::CredentialsMustBeEncrypted);
    assert!(
        err.to_string().contains("neukladaj heslá"),
        "chyba nesie varovanie: {err}"
    );

    // aj operácia to odmietne
    let book = book_with_credentials();
    assert_eq!(
        book.apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetCredentials {
                account: aid(1),
                input: CredentialsInput::Plaintext("heslo".into()),
                actor: AccountRole::Owner,
            }
        )),
        Err(AccountError::CredentialsMustBeEncrypted)
    );
}

#[test]
fn credentials_never_appear_in_debug_output() {
    // Debug rediguje — inak by sa blob dostal do logu aj do výpisu chyby.
    let book = book_with_credentials();
    let account = book.account(aid(1)).unwrap();
    let debug = format!("{account:?}");
    assert!(!debug.contains(SECRET), "Debug uniesť šifrový text: {debug}");
    assert!(debug.contains("redacted"), "Debug má marker redaction");
    let credentials = Credentials::from_input(
        CredentialsInput::Ciphertext(SECRET.into()),
        d("2026-01-01"),
    )
    .unwrap();
    assert!(!format!("{credentials:?}").contains(SECRET));
    // preview neukáže obsah
    assert!(!credentials.preview().contains(SECRET));
}

#[test]
fn credentials_can_be_cleared_by_owner() {
    let book = book_with_credentials();
    let cleared = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::ClearCredentials {
                account: aid(1),
                actor: AccountRole::Admin,
            },
        ))
        .expect("vymazanie");
    assert!(!cleared.account(aid(1)).unwrap().has_credentials());
    assert_eq!(
        cleared.account(aid(1)).unwrap().credentials_for(AccountRole::Owner).unwrap(),
        None
    );
}

#[test]
fn empty_credentials_are_rejected() {
    assert_eq!(
        Credentials::from_input(CredentialsInput::Ciphertext("   ".into()), d("2026-01-01")),
        Err(AccountError::CredentialsEmpty)
    );
}

// ---------------------------------------------------------------------------
// Polia a ich platita (časť 2 zadania)
// ---------------------------------------------------------------------------

#[test]
fn all_fields_round_trip_and_are_validated() {
    let mut dr = draft("Úplný", AccountType::TermDeposit, eur(), 10_000, "2026-01-01");
    dr.number = Some("SK12 3456".into());
    dr.notes = Some("poznámka".into());
    dr.institution = Some("Banka X".into());
    dr.website = Some("https://bankx.example".into());
    dr.contact = Some("info@bankx.example".into());
    dr.icon = Some("bank".into());
    dr.status = AccountStatus::Closed;
    dr.favorite = true;
    dr.statement_lock = Some(StatementLock { from: d("2026-01-31") });

    let book = AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .unwrap();
    let account = book.account(aid(1)).unwrap();
    assert_eq!(account.number.as_deref(), Some("SK12 3456"));
    assert_eq!(account.notes.as_deref(), Some("poznámka"));
    assert_eq!(account.institution.as_deref(), Some("Banka X"));
    assert_eq!(account.website.as_deref(), Some("https://bankx.example"));
    assert_eq!(account.contact.as_deref(), Some("info@bankx.example"));
    assert_eq!(account.icon.as_deref(), Some("bank"));
    assert!(account.is_closed());
    assert!(account.favorite);
    assert_eq!(account.statement_lock, Some(StatementLock { from: d("2026-01-31") }));
    assert_eq!(account.initial_balance, eur_money(10_000));
    assert_eq!(account.initial_balance_date, d("2026-01-01"));
}

#[test]
fn website_must_be_absolute_http_or_https() {
    for bad in ["bank.example", "ftp://bank.example", "http://a b", "https://ok.example x"] {
        let mut dr = draft("Web", AccountType::Checking, eur(), 0, "2026-01-01");
        dr.website = Some(bad.into());
        let err = AccountBook::new(BOOK, eur())
            .apply(&create(1, "2026-01-01", aid(1), dr))
            .expect_err("{bad} nie je platný web");
        assert!(
            matches!(err, AccountError::InvalidWebsite { .. }),
            "nečakaná chyba pre {bad:?}: {err:?}"
        );
    }
    let mut dr = draft("Web", AccountType::Checking, eur(), 0, "2026-01-01");
    dr.website = Some("http://bank.example".into());
    assert!(AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr)).is_ok());
}

#[test]
fn initial_balance_in_foreign_currency_is_rejected() {
    let dr = AccountDraft::new(
        "Zlá mena",
        AccountType::Checking,
        eur(),
        Money::new(100, czk()),
        d("2026-01-01"),
    );
    assert_eq!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr)),
        Err(AccountError::FieldCurrencyMismatch {
            account: AccountId(1),
            field: "initial_balance",
            expected: "EUR".into(),
            got: "CZK".into(),
        })
    );
}

#[test]
fn field_length_limits_are_enforced() {
    let mut dr = draft("Dlhý", AccountType::Checking, eur(), 0, "2026-01-01");
    dr.notes = Some("x".repeat(finance::MAX_NOTES_CHARS + 1));
    assert_eq!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), dr)),
        Err(AccountError::FieldTooLong {
            field: "notes",
            got: finance::MAX_NOTES_CHARS + 1,
            max: finance::MAX_NOTES_CHARS
        })
    );

    let long_name = "y".repeat(finance::MAX_NAME_CHARS + 1);
    let name_dr = draft(&long_name, AccountType::Checking, eur(), 0, "2026-01-01");
    assert_eq!(
        AccountBook::new(BOOK, eur()).apply(&create(1, "2026-01-01", aid(1), name_dr)),
        Err(AccountError::NameTooLong {
            got: finance::MAX_NAME_CHARS + 1,
            max: finance::MAX_NAME_CHARS
        })
    );
}

#[test]
fn patch_can_clear_optional_fields() {
    let mut dr = draft("Plný", AccountType::Checking, eur(), 0, "2026-01-01");
    dr.notes = Some("poz".into());
    dr.number = Some("123".into());
    let book = AccountBook::new(BOOK, eur())
        .apply(&create(1, "2026-01-01", aid(1), dr))
        .unwrap();

    let cleared = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::UpdateAccount {
                account: aid(1),
                patch: AccountPatch {
                    notes: Field::Clear,
                    number: Field::Clear,
                    ..Default::default()
                },
            },
        ))
        .unwrap();
    let account = cleared.account(aid(1)).unwrap();
    assert_eq!(account.notes, None);
    assert_eq!(account.number, None);
}

#[test]
fn statement_lock_blocks_posting_writes_for_f18d() {
    // F18c nedokáže zabrániť write-pathu, ktorý neexistuje — ale drží
    // predikát a chybu, ktorú F18d MUSÍ volať. Smer podľa D-43: zámok
    // zamyká minulosť (dátumy <= dátum zámku), deň po zámku je voľný.
    let book = book_with_eur_account(10_000);
    let book = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetStatementLock {
                account: aid(1),
                lock: StatementLock { from: d("2026-01-31") },
            },
        ))
        .unwrap();

    assert_eq!(
        book.ensure_postings_writable(aid(1), d("2026-01-31")),
        Err(AccountError::StatementLocked {
            account: AccountId(1),
            on: d("2026-01-31"),
            lock_date: d("2026-01-31"),
        })
    );
    assert_eq!(
        book.ensure_postings_writable(aid(1), d("2026-01-30")),
        Err(AccountError::StatementLocked {
            account: AccountId(1),
            on: d("2026-01-30"),
            lock_date: d("2026-01-31"),
        })
    );
    // deň po zámku (aj ďaleko v budúcnosti) voľné
    assert_eq!(book.ensure_postings_writable(aid(1), d("2026-06-01")), Ok(()));

    // odomknutie
    let book = book
        .apply(&op(
            3,
            "2026-03-01",
            AccountOpKind::ClearStatementLock { account: aid(1) },
        ))
        .unwrap();
    assert_eq!(book.ensure_postings_writable(aid(1), d("2026-06-01")), Ok(()));
}

#[test]
fn d43_statement_lock_closes_past_including_lock_day() {
    // D-43 (doc 1018 §2.4): zámok zamyká **minulosť** — transakcie s dátumom
    // <= dátum zámku sú needitovateľné (deň zámku vrátane), deň po zámku a
    // ľubovoľný neskorší dátum je voľný. Opačný smer (zámok od dátumu do
    // budúcnosti) je chyba, ktorú D-43 opravuje.
    let book = book_with_eur_account(10_000);
    let book = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetStatementLock {
                account: aid(1),
                lock: StatementLock { from: d("2026-01-31") },
            },
        ))
        .unwrap();

    // predikát na účte: minulosť vrátane dňa zámku zamknutá, deň po voľný
    let acc = book.account(aid(1)).unwrap();
    assert!(acc.is_statement_locked_on(d("2026-01-30")));
    assert!(acc.is_statement_locked_on(d("2026-01-31")));
    assert!(!acc.is_statement_locked_on(d("2026-02-01")));

    // 1) presne deň zámku -> zamknutý
    assert_eq!(
        book.ensure_postings_writable(aid(1), d("2026-01-31")),
        Err(AccountError::StatementLocked {
            account: AccountId(1),
            on: d("2026-01-31"),
            lock_date: d("2026-01-31"),
        })
    );
    // 2) deň po zámku -> voľný
    assert_eq!(book.ensure_postings_writable(aid(1), d("2026-02-01")), Ok(()));
    // 3) deň pred zámkom -> zamknutý
    assert_eq!(
        book.ensure_postings_writable(aid(1), d("2026-01-30")),
        Err(AccountError::StatementLocked {
            account: AccountId(1),
            on: d("2026-01-30"),
            lock_date: d("2026-01-31"),
        })
    );
    // 4) žiadny zámok -> voľné všade
    let unlocked = book
        .apply(&op(
            3,
            "2026-03-01",
            AccountOpKind::ClearStatementLock { account: aid(1) },
        ))
        .unwrap();
    for date in ["2026-01-30", "2026-01-31", "2026-02-01"] {
        assert_eq!(
            unlocked.ensure_postings_writable(aid(1), d(date)),
            Ok(()),
            "bez zámku musí byť {date} voľný"
        );
    }
}

#[test]
fn account_status_transitions_are_reversible() {
    let book = book_with_eur_account(10_000);
    let closed = book
        .apply(&op(2, "2026-02-01", AccountOpKind::CloseAccount { account: aid(1) }))
        .unwrap();
    assert!(closed.account(aid(1)).unwrap().is_closed());
    let reopened = closed
        .apply(&op(3, "2026-03-01", AccountOpKind::ReopenAccount { account: aid(1) }))
        .unwrap();
    assert!(reopened.account(aid(1)).unwrap().is_open());
}

#[test]
fn navigator_settings_survive_an_operation_and_are_read_back() {
    let book = book_with_eur_account(10_000);
    let settings = NavigatorSettings {
        favorites_only: true,
        hide_closed: true,
        collapsed: vec!["builtin:checking".into()],
        group_order: vec!["builtin:checking".into()],
        account_order: vec![aid(1)],
        section_labels: labels(&[("builtin:checking", "Naše účty")]),
    };
    let next = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetNavigator {
                settings: settings.clone(),
            },
        ))
        .unwrap();
    assert_eq!(next.navigator, settings);

    // label sa ukladá **orezaný**: nastavenie s medzerami okolo prejde a
    // číta sa normalizované — read-back aj zobrazenie sú deterministické
    let padded = NavigatorSettings {
        section_labels: labels(&[("builtin:checking", "  Naše účty  ")]),
        ..Default::default()
    };
    let next2 = book
        .apply(&op(
            2,
            "2026-02-01",
            AccountOpKind::SetNavigator { settings: padded },
        ))
        .unwrap();
    assert_eq!(
        next2
            .navigator
            .section_labels
            .get("builtin:checking")
            .map(String::as_str),
        Some("Naše účty")
    );
}

#[test]
fn posting_view_is_read_only_for_projection_not_an_f18d_operation() {
    // Dôkaz hranice voči F18d: `Posting` sa nedá použiť na zápis.
    // Neexistuje operácia `AddPosting` — kompilátor túto vetu postráda,
    // preto tu test aspoň overí, že projekcia je totálna funkcia nad
    // pohľadom a knihu nemení.
    let book = book_with_eur_account(10_000);
    let account = book.account(aid(1)).unwrap();
    let postings = fixture_postings();
    let before = book.clone();
    let _ = balances(account, &postings, Some(d("2026-03-31"))).unwrap();
    let _ = finance::balance_as_of(account, &postings, d("2026-03-31")).unwrap();
    let _ = finance::project(account, &postings, finance::BalanceQuery::with_future()).unwrap();
    assert_eq!(book, before, "projekcia nesmie meniť knihu");
}
