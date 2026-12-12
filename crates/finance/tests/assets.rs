//! Testy domény majetku (MYHSN-86 / F18k).
//!
//! Testy sú **integrované nad operáciami**, nie nad vnútornými funkciami:
//! doména je čistá funkcia `(stav, operácia) → stav`, takže jediná vec, ktorá
//! sa skúša, je, čo log urobí a čomu zabráni. Každá invarianta má svoj test,
//! pretože guard bez testu je komentár.

use finance::{
    AccountBook, AccountDraft, AccountId, AccountOp, AccountOpKind, AccountType, Asset,
    AssetBook, AssetDraft, AssetError, AssetId, AssetOp, AssetOpKind, AssetStatus, AssetType,
    ApplyAssetsError, AssetValueError, BookId, Currency, LinkId, LinkKind, Money, OpEnvelope,
    RevaluationMethod, RevaluationMode, RevaluationPolicy, TxId,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn book() -> BookId {
    BookId(1)
}

fn d(iso: &str) -> finance::Date {
    finance::Date::from_iso(iso).unwrap()
}

fn eur() -> Currency {
    Currency::iso("EUR").unwrap()
}

fn czk() -> Currency {
    Currency::iso("CZK").unwrap()
}

fn money(minor: i64, c: &Currency) -> Money {
    Money::new(minor, c.clone())
}

fn env(op_id: u64, at: &str) -> OpEnvelope {
    OpEnvelope::new(op_id, d(at), book())
}

fn aop(op_id: u64, at: &str, kind: AssetOpKind) -> AssetOp {
    AssetOp::new(env(op_id, at), kind)
}

fn aid(n: u64) -> AssetId {
    AssetId(n)
}

fn rate(p: i64, scale: u32) -> Decimal {
    Decimal::new(p, scale)
}

fn policy(mode: RevaluationMode, method: RevaluationMethod, annual: Decimal) -> RevaluationPolicy {
    RevaluationPolicy {
        mode,
        method,
        annual_rate: annual,
    }
}

fn draft(id: u64, name: &str, ty: AssetType, c: &Currency, value: i64, opened: &str) -> AssetDraft {
    AssetDraft {
        id: aid(id),
        name: name.to_string(),
        asset_type: ty,
        currency: c.clone(),
        value: money(value, c),
        opened: d(opened),
        account: None,
        policy: RevaluationPolicy::none(),
        notes: String::new(),
    }
}

/// Kniha s jedným majetkom, založeným operáciou `op_id`.
fn one_asset(op_id: u64, name: &str, c: &Currency, value: i64, opened: &str) -> AssetBook {
    AssetBook::new(book())
        .apply(
            &aop(
                op_id,
                opened,
                AssetOpKind::CreateAsset {
                    draft: draft(1, name, AssetType::Other, c, value, opened),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .expect("založenie majetku musí prejsť")
}

/// Účtová kniha s majetkovým účtom v mene `c`.
fn accounts_with_asset_account(c: &Currency) -> AccountBook {
    let mut ab = AccountBook::new(book(), c.clone());
    let dr = AccountDraft::new("Majetok", AccountType::Asset, c.clone(), Money::new(0, c.clone()), d("2026-01-01"));
    ab = ab
        .apply(
            &AccountOp::new(
                env(1, "2026-01-01"),
                AccountOpKind::CreateAccount {
                    account: AccountId(10),
                    draft: dr,
                },
            ),
        )
        .expect("majetkový účet");
    ab
}

// --- typy ---------------------------------------------------------------------

#[test]
fn typy_majetku_maju_kod_text_a_popis() {
    for t in AssetType::ALL {
        assert_eq!(AssetType::from_code(t as u8), Some(t), "kód pre {}", t.as_str());
        assert_eq!(
            AssetType::from_str(t.as_str()),
            Ok(t),
            "textová forma musí byť roundtripovateľná"
        );
        assert!(!t.label_sk().is_empty());
    }
    assert_eq!(AssetType::ALL.len(), 7);
    assert_eq!(AssetType::from_code(7), None);
    assert!(AssetType::from_str("lokomotiva").is_err());
    // slovenské popisy podľa doc 1018 §2.11
    assert_eq!(AssetType::RealEstate.label_sk(), "Nehnuteľnosť");
    assert_eq!(AssetType::Jewellery.label_sk(), "Šperky");
    assert_eq!(AssetType::Other.label_sk(), "Iné");
}

// --- založenie ----------------------------------------------------------------

#[test]
fn zalozim_majetok_a_dostanem_presne_polia() {
    let b = one_asset(1, "Byt Bratislava", &eur(), 25_000_000, "2026-01-01");
    let a = b.asset(aid(1)).unwrap();
    assert_eq!(a.name, "Byt Bratislava");
    assert_eq!(a.currency, eur());
    assert_eq!(a.value, money(25_000_000, &eur()));
    assert_eq!(a.status, AssetStatus::Open);
    assert_eq!(a.closed_on, None);
    // ukotvenie = dátum začiatku, kým nepríde ručné precenenie
    assert_eq!(a.anchor, a.opened);
    assert_eq!(b.asset_count(), 1);
    assert_eq!(b.last_op_id(), Some(1));
}

#[test]
fn id_majetku_nesmie_byt_obsadene() {
    let b = one_asset(1, "Auto", &eur(), 2_000_000, "2026-01-01");
    let e = b
        .apply(
            &aop(
                2,
                "2026-01-02",
                AssetOpKind::CreateAsset {
                    draft: draft(1, "Druhé auto", AssetType::Vehicle, &eur(), 1, "2026-01-02"),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(e, AssetError::AssetIdTaken { book: book(), asset: aid(1) });
}

#[test]
fn nazov_majetku_je_unikatny_v_knihe() {
    let b = one_asset(1, "Obraz", &eur(), 500_000, "2026-01-01");
    let e = b
        .apply(
            &aop(
                2,
                "2026-01-02",
                AssetOpKind::CreateAsset {
                    draft: draft(2, "OBRAZ ", AssetType::Art, &eur(), 1, "2026-01-02"),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::DuplicateName {
            book: book(),
            name: "OBRAZ".to_string(),
            taken_by: aid(1)
        },
        "názov sa porovnáva bez ohľadu na veľkosť a medzery"
    );
}

#[test]
fn v_inych_knihach_sa_nazov_opakovat_sme() {
    let other = AssetBook::new(BookId(2))
        .apply(
            &AssetOp::new(
                OpEnvelope::new(1, d("2026-01-01"), BookId(2)),
                AssetOpKind::CreateAsset {
                    draft: draft(1, "Obraz", AssetType::Art, &eur(), 1, "2026-01-01"),
                },
            ),
            &AccountBook::new(BookId(2), eur()),
        )
        .unwrap();
    assert_eq!(other.asset_count(), 1);
}

#[test]
fn premenovanie_na_cudzi_nazov_je_chyba_pre_mena_sama_sa_sme() {
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(
                    1,
                    "2026-01-01",
                    AssetOpKind::CreateAsset {
                        draft: draft(1, "Auto", AssetType::Vehicle, &eur(), 1, "2026-01-01"),
                    },
                ),
                aop(
                    2,
                    "2026-01-02",
                    AssetOpKind::CreateAsset {
                        draft: draft(2, "Motorka", AssetType::Vehicle, &eur(), 1, "2026-01-02"),
                    },
                ),
            ],
            &AccountBook::new(book(), eur()),
        )
        .unwrap();

    let e = b
        .apply(
            &aop(3, "2026-01-03", AssetOpKind::Rename { asset: aid(2), name: "AUTO".into() }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert!(matches!(e, AssetError::DuplicateName { .. }));

    // premenovanie na vlastný názov (len iná veľkosť) nie je konflikt
    let after = b
        .apply(
            &aop(3, "2026-01-03", AssetOpKind::Rename { asset: aid(1), name: "auto".into() }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap();
    assert_eq!(after.asset(aid(1)).unwrap().name, "auto");
}

#[test]
fn prazdny_a_dlhy_nazov_a_riadiace_znaky_sú_odmietnuté() {
    let ab = AccountBook::new(book(), eur());
    let b = one_asset(1, "Vec", &eur(), 1, "2026-01-01");

    let e = b
        .apply(
            &aop(
                2,
                "2026-01-02",
                AssetOpKind::CreateAsset {
                    draft: draft(2, "   ", AssetType::Other, &eur(), 1, "2026-01-02"),
                },
            ),
            &ab,
        )
        .unwrap_err();
    assert!(matches!(e, AssetError::AccountField(_)), "prázdny názov: {e:?}");

    let long = "x".repeat(201);
    let e = b
        .apply(
            &aop(
                3,
                "2026-01-03",
                AssetOpKind::CreateAsset {
                    draft: draft(3, &long, AssetType::Other, &eur(), 1, "2026-01-03"),
                },
            ),
            &ab,
        )
        .unwrap_err();
    assert!(matches!(e, AssetError::AccountField(_)), "201 znakov: {e:?}");

    let e = b
        .apply(
            &aop(
                4,
                "2026-01-04",
                AssetOpKind::CreateAsset {
                    draft: draft(4, "obelisk\u{7}", AssetType::Other, &eur(), 1, "2026-01-04"),
                },
            ),
            &ab,
        )
        .unwrap_err();
    assert!(matches!(e, AssetError::AccountField(_)), "riadiaci znak: {e:?}");
}

// --- invarianty logu ----------------------------------------------------------

#[test]
fn op_id_musi_ostro_stupat() {
    let b = one_asset(5, "Auto", &eur(), 1, "2026-01-01");
    let e = b
        .apply(
            &aop(5, "2026-01-02", AssetOpKind::Rename { asset: aid(1), name: "Iné".into() }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(e, AssetError::NonMonotonicOp { previous: 5, got: 5 });
}

#[test]
fn operacia_z_inej_knihy_sem_nepatri() {
    let b = one_asset(1, "Auto", &eur(), 1, "2026-01-01");
    let e = b
        .apply(
            &AssetOp::new(
                OpEnvelope::new(2, d("2026-01-02"), BookId(99)),
                AssetOpKind::Rename { asset: aid(1), name: "X".into() },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(e, AssetError::BookMismatch { expected: book(), got: BookId(99) });
}

#[test]
fn neznamy_majetok_je_chyba_ne_panika() {
    let b = AssetBook::new(book());
    let e = b
        .apply(
            &aop(1, "2026-01-01", AssetOpKind::Rename { asset: aid(42), name: "X".into() }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(e, AssetError::UnknownAsset { book: book(), asset: aid(42) });
    let e = b.value_at(aid(42), d("2026-06-01")).unwrap_err();
    assert_eq!(e, AssetValueError::UnknownAsset { book: book(), asset: aid(42) });
}

#[test]
fn apply_all_povie_ktora_operacia_zlyhala() {
    let b = one_asset(1, "Auto", &eur(), 1, "2026-01-01");
    let e = b
        .apply_all(
            &[
                aop(2, "2026-01-02", AssetOpKind::Rename { asset: aid(1), name: "Auto II".into() }),
                aop(3, "2026-01-03", AssetOpKind::Rename { asset: aid(77), name: "X".into() }),
            ],
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(
        e,
        ApplyAssetsError {
            index: 1,
            source: AssetError::UnknownAsset { book: book(), asset: aid(77) }
        }
    );
}

// --- mena a účet --------------------------------------------------------------

#[test]
fn hodnota_musi_byt_v_mene_majetku() {
    let mut dr = draft(1, "Dovoz", AssetType::Other, &eur(), 1, "2026-01-01");
    dr.value = money(1, &czk());
    let e = AssetBook::new(book())
        .apply(
            &aop(1, "2026-01-01", AssetOpKind::CreateAsset { draft: dr }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::CurrencyMismatch {
            asset: aid(1),
            asset_currency: eur(),
            value_currency: czk()
        }
    );
}

#[test]
fn ucet_musi_existovat() {
    let ab = AccountBook::new(book(), eur());
    let mut dr = draft(1, "Byt", AssetType::RealEstate, &eur(), 1, "2026-01-01");
    dr.account = Some(AccountId(10));
    let e = AssetBook::new(book())
        .apply(
            &aop(1, "2026-01-01", AssetOpKind::CreateAsset { draft: dr }),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::UnknownAccount { book: book(), account: AccountId(10) });
}

#[test]
fn ucet_musi_byt_majetkoveho_typu() {
    let mut ab = AccountBook::new(book(), eur());
    ab = ab
        .apply(
            &AccountOp::new(
                env(1, "2026-01-01"),
                AccountOpKind::CreateAccount {
                    account: AccountId(11),
                    draft: AccountDraft::new("Bežný", AccountType::Checking, eur(), Money::new(0, eur()), d("2026-01-01")),
                },
            ),
        )
        .unwrap();
    let mut dr = draft(1, "Byt", AssetType::RealEstate, &eur(), 1, "2026-01-01");
    dr.account = Some(AccountId(11));
    let e = AssetBook::new(book())
        .apply(
            &aop(1, "2026-01-01", AssetOpKind::CreateAsset { draft: dr }),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::NotAssetAccount { account: AccountId(11) });
}

#[test]
fn mena_majetku_a_jeho_uctu_sa_musia_rovnat() {
    let ab = accounts_with_asset_account(&czk());
    let mut dr = draft(1, "Dovoz", AssetType::Other, &eur(), 1, "2026-01-01");
    dr.account = Some(AccountId(10));
    let e = AssetBook::new(book())
        .apply(
            &aop(1, "2026-01-01", AssetOpKind::CreateAsset { draft: dr }),
            &ab,
        )
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::AccountCurrencyMismatch {
            asset: aid(1),
            account: AccountId(10),
            asset_currency: eur(),
            account_currency: czk()
        }
    );
}

#[test]
fn ucet_priradim_a_odoberiem() {
    let ab = accounts_with_asset_account(&eur());
    let b = one_asset(1, "Byt", &eur(), 1, "2026-01-01");
    let b = b
        .apply(
            &aop(2, "2026-01-02", AssetOpKind::AttachAccount { asset: aid(1), account: Some(AccountId(10)) }),
            &ab,
        )
        .unwrap();
    assert_eq!(b.asset(aid(1)).unwrap().account, Some(AccountId(10)));
    let b = b
        .apply(
            &aop(3, "2026-01-03", AssetOpKind::AttachAccount { asset: aid(1), account: None }),
            &ab,
        )
        .unwrap();
    assert_eq!(b.asset(aid(1)).unwrap().account, None);
}

// --- precenenie ---------------------------------------------------------------

#[test]
fn manualne_precenenie_nastavi_zaklad_a_ukotvenie() {
    let b = one_asset(1, "Obraz", &eur(), 1_000_000, "2026-01-01");
    let b = b
        .apply(
            &aop(
                2,
                "2028-05-01",
                AssetOpKind::Revalue {
                    asset: aid(1),
                    on: d("2028-05-01"),
                    value: money(1_800_000, &eur()),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap();
    let a = b.asset(aid(1)).unwrap();
    assert_eq!(a.value, money(1_800_000, &eur()));
    assert_eq!(a.anchor, d("2028-05-01"), "projekcia sa po precenení poína od precenenia");
    assert_eq!(a.opened, d("2026-01-01"), "dátum začiatku ostáva");
}

#[test]
fn precenenie_v_inej_mene_je_chyba() {
    let b = one_asset(1, "Obraz", &eur(), 1_000_000, "2026-01-01");
    let e = b
        .apply(
            &aop(
                2,
                "2028-05-01",
                AssetOpKind::Revalue {
                    asset: aid(1),
                    on: d("2028-05-01"),
                    value: money(1_800_000, &czk()),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::CurrencyMismatch {
            asset: aid(1),
            asset_currency: eur(),
            value_currency: czk()
        }
    );
}

#[test]
fn precenenie_nemoze_byt_pred_zaciatkom() {
    let b = one_asset(1, "Obraz", &eur(), 1_000_000, "2026-06-01");
    let e = b
        .apply(
            &aop(
                2,
                "2026-01-01",
                AssetOpKind::Revalue {
                    asset: aid(1),
                    on: d("2026-01-01"),
                    value: money(1, &eur()),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::DateBeforeOpen {
            asset: aid(1),
            opened: d("2026-06-01"),
            on: d("2026-01-01")
        }
    );
}

#[test]
fn precenenie_po_zatvoreni_je_chyba() {
    let ab = AccountBook::new(book(), eur());
    let b = one_asset(1, "Auto", &eur(), 2_000_000, "2026-01-01");
    let b = b
        .apply(&aop(2, "2027-01-01", AssetOpKind::Close { asset: aid(1), on: d("2027-01-01") }), &ab)
        .unwrap();
    let e = b
        .apply(
            &aop(
                3,
                "2028-01-01",
                AssetOpKind::Revalue {
                    asset: aid(1),
                    on: d("2028-01-01"),
                    value: money(1, &eur()),
                },
            ),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::AssetClosed { asset: aid(1), closed_on: d("2027-01-01") });
}

#[test]
fn precenenie_na_uzamknutom_ucte_je_chyba() {
    let mut ab = accounts_with_asset_account(&eur());
    // uzamkni výpis **do** 2027-01-01 (rozhodnutie directora D-43:
    // zámok zamyká minulosť, needitovateľné sú dátumy <= dátum zámku)
    ab = ab
        .apply(
            &AccountOp::new(
                env(2, "2026-02-01"),
                AccountOpKind::SetStatementLock {
                    account: AccountId(10),
                    lock: finance::StatementLock {
                        from: d("2027-01-01"),
                    },
                },
            ),
        )
        .unwrap();

    let b = AssetBook::new(book())
        .apply(
            &aop(
                1,
                "2026-01-01",
                AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Byt", AssetType::RealEstate, &eur(), 10_000_000, "2026-01-01");
                        dr.account = Some(AccountId(10));
                        dr
                    },
                },
            ),
            &ab,
        )
        .unwrap();

    let e = b
        .apply(
            &aop(
                2,
                "2026-12-01",
                AssetOpKind::Revalue {
                    asset: aid(1),
                    on: d("2026-12-01"),
                    value: money(12_000_000, &eur()),
                },
            ),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::AccountNotWritable { asset: aid(1) });

    // **P2 z reviewu M3 — boundary:** zámok zahŕňa aj samotný dátum zámku
    // (`on <= lock_date`, `book.rs:209`). Presne na dátume zámku musí padnúť
    // tá istá chyba; bez tohto testu by prešla mutácia `on <= lock` → `on < lock`.
    let e = b
        .apply(
            &aop(
                3,
                "2027-01-01",
                AssetOpKind::Revalue {
                    asset: aid(1),
                    on: d("2027-01-01"),
                    value: money(12_000_000, &eur()),
                },
            ),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::AccountNotWritable { asset: aid(1) });

    // D-43: deň po dátume zámku už precenenie prejde
    b.apply(
        &aop(
            4,
            "2027-01-02",
            AssetOpKind::Revalue {
                asset: aid(1),
                on: d("2027-01-02"),
                value: money(12_000_000, &eur()),
            },
        ),
        &ab,
    )
    .expect("precenenie deň po dátume zámku musí prejsť (D-43)");
}

// --- politika a projekcia -----------------------------------------------------

#[test]
fn politika_mimo_rozsah_sa_nedostane_dnu() {
    let b = one_asset(1, "Auto", &eur(), 2_000_000, "2026-01-01");
    let e = b
        .apply(
            &aop(
                2,
                "2026-01-02",
                AssetOpKind::SetPolicy {
                    asset: aid(1),
                    policy: policy(RevaluationMode::Depreciates, RevaluationMethod::PercentCompound, rate(1001, 0)),
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(e, AssetError::PolicyRateOutOfRange { value: rate(1001, 0) });

    // priamo v draftu to prejde tiež
    let mut dr = draft(2, "Druhý", AssetType::Vehicle, &eur(), 1, "2026-01-02");
    dr.policy = policy(RevaluationMode::Depreciates, RevaluationMethod::Linear, rate(-1, 0));
    let e = AssetBook::new(book())
        .apply(
            &aop(3, "2026-01-03", AssetOpKind::CreateAsset { draft: dr }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(e, AssetError::PolicyRateOutOfRange { value: rate(-1, 0) });
}

#[test]
fn hodnota_k_datumu_pocita_politiku() {
    let b = AssetBook::new(book())
        .apply(
            &aop(
                1,
                "2026-01-01",
                AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Auto", AssetType::Vehicle, &eur(), 2_000_000, "2026-01-01");
                        dr.policy = policy(RevaluationMode::Depreciates, RevaluationMethod::PercentCompound, rate(20, 0));
                        dr
                    },
                },
            ),
            &AccountBook::new(book(), eur()),
        )
        .unwrap();
    // 20 000 € × 0,8³ = 10 240 €
    let v = b.value_at(aid(1), d("2029-01-01")).unwrap();
    assert_eq!(v.years, 3);
    assert_eq!(v.value, money(1_024_000, &eur()));
    // bez politiky by hodnota stála
    let plain = one_asset(1, "Auto", &eur(), 2_000_000, "2026-01-01");
    assert_eq!(plain.value_at(aid(1), d("2029-01-01")).unwrap().value, money(2_000_000, &eur()));
}

#[test]
fn zatvoreny_majetok_dalej_nemeni_hodnotu() {
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply(
            &aop(
                1,
                "2026-01-01",
                AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Auto", AssetType::Vehicle, &eur(), 2_000_000, "2026-01-01");
                        dr.policy = policy(RevaluationMode::Depreciates, RevaluationMethod::Linear, rate(10, 0));
                        dr
                    },
                },
            ),
            &ab,
        )
        .unwrap();
    // zatvorenie 2028-01-01 → projekcia sa zamrazí k tomuto dátumu (2 roky)
    let b = b
        .apply(&aop(2, "2028-01-01", AssetOpKind::Close { asset: aid(1), on: d("2028-01-01") }), &ab)
        .unwrap();
    let at_close = b.value_at(aid(1), d("2028-01-01")).unwrap().value;
    let much_later = b.value_at(aid(1), d("2035-01-01")).unwrap().value;
    assert_eq!(at_close, much_later, "zatvorený majetok nesmie rásť ani klesať");
    // 20 000 × (1 − 0,20) = 16 000 €
    assert_eq!(at_close, money(1_600_000, &eur()));
}

// --- stav ---------------------------------------------------------------------

#[test]
fn zatvorenie_a_obnova() {
    let ab = AccountBook::new(book(), eur());
    let b = one_asset(1, "Auto", &eur(), 1, "2026-01-01");
    let b = b
        .apply(&aop(2, "2027-06-01", AssetOpKind::Close { asset: aid(1), on: d("2027-06-01") }), &ab)
        .unwrap();
    assert_eq!(b.asset(aid(1)).unwrap().status, AssetStatus::Closed);
    assert_eq!(b.asset(aid(1)).unwrap().closed_on, Some(d("2027-06-01")));

    let e = b
        .apply(&aop(3, "2027-07-01", AssetOpKind::Close { asset: aid(1), on: d("2027-07-01") }), &ab)
        .unwrap_err();
    assert_eq!(e, AssetError::AlreadyClosed { asset: aid(1) });

    let b = b.apply(&aop(4, "2027-08-01", AssetOpKind::Reopen { asset: aid(1) }), &ab).unwrap();
    assert_eq!(b.asset(aid(1)).unwrap().status, AssetStatus::Open);
    assert_eq!(b.asset(aid(1)).unwrap().closed_on, None);

    let e = b.apply(&aop(5, "2027-09-01", AssetOpKind::Reopen { asset: aid(1) }), &ab).unwrap_err();
    assert_eq!(e, AssetError::AlreadyOpen { asset: aid(1) });
}

#[test]
fn zatvorenie_nemoze_predchadzat_zaciatku() {
    let b = one_asset(1, "Auto", &eur(), 1, "2026-06-01");
    let e = b
        .apply(&aop(2, "2026-01-01", AssetOpKind::Close { asset: aid(1), on: d("2026-01-01") }), &AccountBook::new(book(), eur()))
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::DateBeforeOpen {
            asset: aid(1),
            opened: d("2026-06-01"),
            on: d("2026-01-01")
        }
    );
}

// --- väzby na transakcie ------------------------------------------------------

#[test]
fn nakup_a_predaj_nastanu_prave_raz() {
    let ab = AccountBook::new(book(), eur());
    let b = one_asset(1, "Obraz", &eur(), 500_000, "2026-01-01");
    let b = b
        .apply(
            &aop(2, "2026-01-01", AssetOpKind::LinkTxn { link: LinkId(1), asset: aid(1), txn: TxId(100), kind: LinkKind::Purchase, on: d("2026-01-01") }),
            &ab,
        )
        .unwrap();
    assert_eq!(b.links_for(aid(1)).len(), 1);

    let e = b
        .apply(
            &aop(3, "2026-02-01", AssetOpKind::LinkTxn { link: LinkId(2), asset: aid(1), txn: TxId(101), kind: LinkKind::Purchase, on: d("2026-02-01") }),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::DuplicateLifecycleLink { asset: aid(1), kind: LinkKind::Purchase });

    // úpravy a prevody obmedzené nie sú
    let b = b
        .apply_all(
            &[
                aop(3, "2026-03-01", AssetOpKind::LinkTxn { link: LinkId(2), asset: aid(1), txn: TxId(102), kind: LinkKind::Adjustment, on: d("2026-03-01") }),
                aop(4, "2026-04-01", AssetOpKind::LinkTxn { link: LinkId(3), asset: aid(1), txn: TxId(103), kind: LinkKind::Adjustment, on: d("2026-04-01") }),
                aop(5, "2027-01-01", AssetOpKind::LinkTxn { link: LinkId(4), asset: aid(1), txn: TxId(104), kind: LinkKind::Sale, on: d("2027-01-01") }),
            ],
            &ab,
        )
        .unwrap();
    assert_eq!(b.links_for(aid(1)).len(), 4);
}

#[test]
fn id_vazby_je_unikatne_a_neznamu_vazu_nemozno_odobrat() {
    let ab = AccountBook::new(book(), eur());
    let b = one_asset(1, "Obraz", &eur(), 1, "2026-01-01");
    let b = b
        .apply(
            &aop(2, "2026-01-01", AssetOpKind::LinkTxn { link: LinkId(1), asset: aid(1), txn: TxId(1), kind: LinkKind::Purchase, on: d("2026-01-01") }),
            &ab,
        )
        .unwrap();
    let e = b
        .apply(
            &aop(3, "2026-01-02", AssetOpKind::LinkTxn { link: LinkId(1), asset: aid(1), txn: TxId(2), kind: LinkKind::Sale, on: d("2026-01-02") }),
            &ab,
        )
        .unwrap_err();
    assert_eq!(e, AssetError::DuplicateLink { link: LinkId(1) });

    let e = b.apply(&aop(4, "2026-01-03", AssetOpKind::UnlinkTxn { link: LinkId(9) }), &ab).unwrap_err();
    assert_eq!(e, AssetError::UnknownLink { link: LinkId(9) });

    let b = b.apply(&aop(4, "2026-01-03", AssetOpKind::UnlinkTxn { link: LinkId(1) }), &ab).unwrap();
    assert!(b.links_for(aid(1)).is_empty());
}

#[test]
fn vazba_nemoze_byt_pred_zaciatkom_majetku() {
    let b = one_asset(1, "Obraz", &eur(), 1, "2026-06-01");
    let e = b
        .apply(
            &aop(2, "2026-01-01", AssetOpKind::LinkTxn { link: LinkId(1), asset: aid(1), txn: TxId(1), kind: LinkKind::Purchase, on: d("2026-01-01") }),
            &AccountBook::new(book(), eur()),
        )
        .unwrap_err();
    assert_eq!(
        e,
        AssetError::DateBeforeOpen {
            asset: aid(1),
            opened: d("2026-06-01"),
            on: d("2026-01-01")
        }
    );
}

#[test]
fn majetok_s_vazbami_sa_mazat_neda() {
    let ab = AccountBook::new(book(), eur());
    let b = one_asset(1, "Obraz", &eur(), 1, "2026-01-01");
    let b = b
        .apply(
            &aop(2, "2026-01-01", AssetOpKind::LinkTxn { link: LinkId(1), asset: aid(1), txn: TxId(1), kind: LinkKind::Purchase, on: d("2026-01-01") }),
            &ab,
        )
        .unwrap();
    let e = b.apply(&aop(3, "2026-02-01", AssetOpKind::Delete { asset: aid(1) }), &ab).unwrap_err();
    assert_eq!(e, AssetError::AssetHasHistory { asset: aid(1), links: 1 });

    // bez väzieb sa mazať dá
    let plain = one_asset(1, "Dočasný", &eur(), 1, "2026-01-01");
    let after = plain.apply(&aop(2, "2026-02-01", AssetOpKind::Delete { asset: aid(1) }), &ab).unwrap();
    assert_eq!(after.asset_count(), 0);
    assert!(after.asset(aid(1)).is_none());
}

// --- čisté imanie -------------------------------------------------------------

#[test]
fn ciste_imanie_scitava_po_menach_nikoli_napriec() {
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset { draft: draft(1, "Byt", AssetType::RealEstate, &eur(), 20_000_000, "2026-01-01") }),
                aop(2, "2026-01-01", AssetOpKind::CreateAsset { draft: draft(2, "Dovoz", AssetType::Vehicle, &czk(), 50_000_000, "2026-01-01") }),
                aop(3, "2026-01-01", AssetOpKind::CreateAsset { draft: draft(3, "Šperky", AssetType::Jewellery, &eur(), 1_000_000, "2026-01-01") }),
            ],
            &ab,
        )
        .unwrap();
    let nw = b.net_worth(d("2026-06-01"));
    assert_eq!(nw.totals_by_currency.len(), 2, "EUR a CZK, nikdy jeden súčet");
    let eur_total = nw.totals_by_currency.iter().find(|(c, _)| *c == eur()).unwrap().1.clone();
    let czk_total = nw.totals_by_currency.iter().find(|(c, _)| *c == czk()).unwrap().1.clone();
    assert_eq!(eur_total, money(21_000_000, &eur()));
    assert_eq!(czk_total, money(50_000_000, &czk()));
    assert_eq!(nw.floored, 0);
    assert_eq!(nw.overflowed, 0);
    // zoradenie je deterministické (podľa kódu meny)
    let codes: Vec<&str> = nw.totals_by_currency.iter().map(|(c, _)| c.code.as_str()).collect();
    assert_eq!(codes, vec!["CZK", "EUR"]);
}

#[test]
fn ciste_imanie_zohladna_precenenie_a_zatvorenie() {
    // **D-46 (rozhodnutie directora, 2026-11-20):** uzavretý majetok **nie je**
    // v aktuálnom čistom imaní. Pôvodné znenie tohto testu tvrdilo opak — že
    // Auto je v imaní aj v roku 2035, sedem rokov po uzavretí, za 1 600 000 €.
    // Chyba bola zapísaná v teste, nie v špecifikácii, a zelená suite ju len
    // potvrdzovala. Zamrazená hodnota patrí do **histórie** majetku
    // (`value_at`), nie do aktuálneho súčtu.
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Auto", AssetType::Vehicle, &eur(), 2_000_000, "2026-01-01");
                        dr.policy = policy(RevaluationMode::Depreciates, RevaluationMethod::Linear, rate(10, 0));
                        dr
                    },
                }),
                aop(2, "2028-01-01", AssetOpKind::Close { asset: aid(1), on: d("2028-01-01") }),
            ],
            &ab,
        )
        .unwrap();

    // K dátumu uzavretia ešte v imaní je — a so zamrznutou hodnotou, lebo
    // 20 % lineárny odpis sa po uzavretí ďalej nepočíta.
    let at_close = b.net_worth(d("2028-01-01"));
    assert_eq!(at_close.totals_by_currency[0].1, money(1_600_000, &eur()));

    // O sedem rokov neskôr už v imaní nie je vôbec.
    let later = b.net_worth(d("2035-01-01"));
    assert!(later.totals_by_currency.is_empty(), "D-46: uzavretý majetok nesmie byť v aktuálnom imaní");
    // Vynechaný majetok nesmie skončiť v počítadlách — tie priznávajú
    // majetky, ktoré sa do súčtu pokúšame zaradiť.
    assert_eq!(later.floored, 0);
    assert_eq!(later.overflowed, 0);

    // Historická hodnota majetku sa zobrazuje naďalej a je zamrznutá.
    assert_eq!(b.value_at(aid(1), d("2035-01-01")).unwrap().value, money(1_600_000, &eur()));
}

#[test]
fn ciste_imanie_hranica_datumu_uzavretia() {
    // **D-46 a D-43 zdieľajú tú istú pascu:** `>` versus `>=`. Na dátume
    // uzavretia ešte majetok v imaní je, o deň neskôr už nie. Bez tohto testu
    // by o deň posunutá hranica prešla zelená — a o deň posunutá hranica je
    // presne to, čo pri zámku výpisu odhalil D-43.
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: draft(1, "Byt", AssetType::RealEstate, &eur(), 20_000_000, "2026-01-01"),
                }),
                aop(2, "2028-01-01", AssetOpKind::Close { asset: aid(1), on: d("2028-01-01") }),
            ],
            &ab,
        )
        .unwrap();

    assert_eq!(b.net_worth(d("2027-12-31")).totals_by_currency.len(), 1, "pred uzavretím v imaní je");
    assert_eq!(b.net_worth(d("2028-01-01")).totals_by_currency.len(), 1, "na dátume uzavretia ešte v imaní je");
    assert!(b.net_worth(d("2028-01-02")).totals_by_currency.is_empty(), "o deň neskôr už v imaní nie je");
}

#[test]
fn ciste_imanie_po_obnove_znovu_zahrnuje() {
    // Filter sa pozerá na `closed_on`, nie na minulosť majetku. Po obnove je
    // `closed_on` žiadny a majetok sa do imania vracia — inak by `Reopen`
    // bol len dekoratívny a obnovenej majetok by zostal neviditeľný.
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: draft(1, "Auto", AssetType::Vehicle, &eur(), 2_000_000, "2026-01-01"),
                }),
                aop(2, "2027-06-01", AssetOpKind::Close { asset: aid(1), on: d("2027-06-01") }),
                aop(3, "2027-08-01", AssetOpKind::Reopen { asset: aid(1) }),
            ],
            &ab,
        )
        .unwrap();
    assert_eq!(b.asset(aid(1)).unwrap().closed_on, None);
    assert_eq!(b.net_worth(d("2027-09-01")).totals_by_currency.len(), 1, "po obnove je majetok opäť v imaní");
}

#[test]
fn ciste_imanie_zatvoreny_majetok_nesmie_vylucit_nasledujuce() {
    // **Stráž proti mutácii `continue` → `break`.** Všetky ostatné testy imania
    // majú v knihe jeden majetok, takže filter v slučke môže pokojne `break`núť
    // a súčet by bol stále správny — chyba sa ukáže až pri dvoch majetkoch, kde
    // uzavretý stojí pred otvoreným. Tu je Auto (uzavretý 2028-01-01) prvý a Byt
    // druhý: o deň neskôr musí ostať len Byt, nie prázdny súčet.
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Auto", AssetType::Vehicle, &eur(), 2_000_000, "2026-01-01");
                        dr.policy = policy(RevaluationMode::Depreciates, RevaluationMethod::Linear, rate(10, 0));
                        dr
                    },
                }),
                aop(2, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: draft(2, "Byt", AssetType::RealEstate, &eur(), 25_000_000, "2026-01-01"),
                }),
                aop(3, "2028-01-01", AssetOpKind::Close { asset: aid(1), on: d("2028-01-01") }),
            ],
            &ab,
        )
        .unwrap();
    // na dátume uzavretia: Auto 1 600 000 + Byt 25 000 000
    assert_eq!(b.net_worth(d("2028-01-01")).totals_by_currency[0].1, money(26_600_000, &eur()));
    // o deň neskôr: len Byt — nesmie zmiznúť ani to, čo nasleduje za uzavretým
    let po = b.net_worth(d("2028-01-02"));
    assert_eq!(po.totals_by_currency.len(), 1, "Byt musí ostať v imaní");
    assert_eq!(po.totals_by_currency[0].1, money(25_000_000, &eur()));
}

// --- počítadlá priznania (floored / overflowed) -------------------------------

#[test]
fn ciste_imanie_prizna_podrezanie_hodnoty_v_pocitadle() {
    // `floored` nie je mŕtve počítadlo. Podrezanie nastane v **lineárnom**
    // znehodnocovaní, kde `1 − n·r` je záporné; sadzba 60 % je v povolenom
    // rozsahu (`MAX_REVALUATION_RATE_PERCENT = 1000`) a write path ju
    // neodmietne — `create` kontroluje iba rozsah sadzby
    // (`asset.rs:676`), nie súčin sadzby a počtu rokov.
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Auto", AssetType::Vehicle, &eur(), 2_000_000, "2026-01-01");
                        dr.policy = policy(RevaluationMode::Depreciates, RevaluationMethod::Linear, rate(60, 0));
                        dr
                    },
                }),
            ],
            &ab,
        )
        .unwrap();

    // Dva celé roky: 1 − 2·0,6 = −0,2 → `raw` je záporné → hodnota 0 a príznak.
    let pri_podrezani = b.net_worth(d("2028-01-01"));
    assert_eq!(pri_podrezani.floored, 1, "podrezanie sa musí v imaní priznať");
    assert_eq!(pri_podrezani.overflowed, 0, "podrezanie nie je pretečenie");
    assert_eq!(pri_podrezani.totals_by_currency.len(), 1, "podrezaný majetok v súčte zostáva");
    assert_eq!(
        pri_podrezani.totals_by_currency[0].1,
        money(0, &eur()),
        "podrezaná hodnota je nula, nikdy zápor"
    );

    // O rok skôr (1 − 0,6 = 0,4) sa nepodrezáva nič — počítadlo nesmie svietiť
    // trvalo, inak by FE (karta 425) nevedel rozlíšiť okraj od priemeru.
    let pred_podrezanim = b.net_worth(d("2027-01-01"));
    assert_eq!(pred_podrezanim.floored, 0);
    assert_eq!(pred_podrezanim.totals_by_currency[0].1, money(800_000, &eur()));
}

#[test]
fn ciste_imanie_prizna_pretecenu_projekciu_v_pocitadle() {
    // `overflowed` má v `net_worth` dve vetvy a obe sú dosiahnuteľné:
    // (a) zlyhá projekcia, (b) pretiecne sčítanie. Testuje sa jedna i druhá,
    // lebo FE karta 425 zobrazuje jedno číslo z oboch.

    // (a) projekcia zlyhá — viac ročných krokov, než je
    // `MAX_REVALUATION_YEARS` (200). Dátumy sú v rozsahu, ktorý pripúšťa aj
    // uzol (rok 1000..=9999), žiadny guard tu nebráni.
    let ab = AccountBook::new(book(), eur());
    let b = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2000-01-01", AssetOpKind::CreateAsset {
                    draft: {
                        let mut dr = draft(1, "Podiel", AssetType::Other, &eur(), 1_000_000, "2000-01-01");
                        dr.policy = policy(RevaluationMode::Appreciates, RevaluationMethod::PercentCompound, rate(5, 0));
                        dr
                    },
                }),
            ],
            &ab,
        )
        .unwrap();

    // 201 rokov > 200 → `TooManyYears` → majetok sa prizná, nezmizne potichu.
    let prilis_dlho = b.net_worth(d("2201-01-01"));
    assert_eq!(prilis_dlho.overflowed, 1, "zlyhaná projekcia sa musí priznať");
    assert_eq!(prilis_dlho.floored, 0);
    assert!(prilis_dlho.totals_by_currency.is_empty(), "majetok bez hodnoty do súčtu nevstupuje");

    // Presne 200 krokov ešte prejde — počítadlo je hranica, nie stály stav.
    let na_hranici = b.net_worth(d("2200-01-01"));
    assert_eq!(na_hranici.overflowed, 0);
    assert_eq!(na_hranici.totals_by_currency.len(), 1);

    // (b) sčítanie pretiecne — dva majetky tej istej meny, ktorých súčet
    // nevyjde v i64 minor units. `checked_add` nedá tiché pretáčanie,
    // `net_worth` to prizná v `overflowed` (asset.rs:481).
    let velke = AssetBook::new(book())
        .apply_all(
            &[
                aop(1, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: draft(1, "Poklad A", AssetType::Cash, &eur(), i64::MAX, "2026-01-01"),
                }),
                aop(2, "2026-01-01", AssetOpKind::CreateAsset {
                    draft: draft(2, "Poklad B", AssetType::Cash, &eur(), 1, "2026-01-01"),
                }),
            ],
            &ab,
        )
        .unwrap();
    let sucet = velke.net_worth(d("2026-06-01"));
    assert_eq!(sucet.overflowed, 1, "pretiečené sčítanie sa musí priznať");
    assert_eq!(sucet.floored, 0);
    assert_eq!(
        sucet.totals_by_currency[0].1,
        money(i64::MAX, &eur()),
        "sčítanie, ktoré neprešlo, nesmie ukázať pretáčanie"
    );
}

// --- determinizmus ------------------------------------------------------------

#[test]
fn dva_prechody_tym_istym_logom_daju_identicky_vysledok() {
    let ab = AccountBook::new(book(), eur());
    let ops = vec![
        aop(1, "2026-01-01", AssetOpKind::CreateAsset {
            draft: {
                let mut dr = draft(1, "Byt", AssetType::RealEstate, &eur(), 25_000_000, "2026-01-01");
                dr.policy = policy(RevaluationMode::Appreciates, RevaluationMethod::PercentCompound, rate(7, 1)); // 0,7 %
                dr.notes = "kolaudácia 2026".to_string();
                dr
            },
        }),
        aop(2, "2027-05-01", AssetOpKind::Revalue { asset: aid(1), on: d("2027-05-01"), value: money(26_000_000, &eur()) }),
        aop(3, "2027-06-01", AssetOpKind::LinkTxn { link: LinkId(1), asset: aid(1), txn: TxId(7), kind: LinkKind::Adjustment, on: d("2027-06-01") }),
        aop(4, "2027-07-01", AssetOpKind::SetPolicy { asset: aid(1), policy: policy(RevaluationMode::Appreciates, RevaluationMethod::Linear, rate(3, 0)) }),
    ];
    let once = AssetBook::new(book()).apply_all(&ops, &ab).unwrap();
    let twice = AssetBook::new(book()).apply_all(&ops, &ab).unwrap();
    assert_eq!(once, twice);
    assert_eq!(once.value_at(aid(1), d("2030-01-01")).unwrap(), twice.value_at(aid(1), d("2030-01-01")).unwrap());
    assert_eq!(once.net_worth(d("2030-01-01")), twice.net_worth(d("2030-01-01")));
}

#[test]
fn porovnanie_dvojice_testov_dava_rovnaky_vysledok() {
    // poistka, že `Asset` a `Valuation` sa dajú porovnávať (testy na to stoja)
    let a: Asset = one_asset(1, "X", &eur(), 1, "2026-01-01").asset(aid(1)).unwrap().clone();
    let b: Asset = one_asset(1, "X", &eur(), 1, "2026-01-01").asset(aid(1)).unwrap().clone();
    assert_eq!(a, b);
    let _ = a;
}
