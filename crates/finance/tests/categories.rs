//! Kategórie (MYHSN-80 / F18e) — rez 1: vnorené kategórie.
//!
//! Testy sú písané tak, aby každá invarianta mala svoj test a hranica bola
//! testovaná **z oboch strán** (tesne pod a tesne nad). Dôvod: pri D-43 a D-46
//! sme zistili, že takmer všetky chyby tohto modulu sú o hranici dňa alebo
//! hĺbky, nie o hlavnej ceste.

use finance::{
    cat_op, ApplyCategoriesError, CategoryError, CategoryId, CategoryKind, CategoryOpKind, CategoryTree, BookId, Date, MAX_DEPTH,
};

fn book() -> BookId {
    BookId(1)
}

fn d(iso: &str) -> Date {
    Date::from_iso(iso).unwrap()
}

fn cid(n: u64) -> CategoryId {
    CategoryId(n)
}

fn create(id: u64, parent: Option<CategoryId>, name: &str, kind: CategoryKind) -> CategoryOpKind {
    CategoryOpKind::Create(finance::CategoryDraft {
        id: cid(id),
        parent,
        name: name.to_string(),
        kind,
    })
}

/// Strom: Jedlo → Dovozy → Mrazené jedlo, plus Doprava na vrchnej úrovni.
fn sample() -> CategoryTree {
    let ops = [
        cat_op(1, d("2026-01-01"), book(), create(1, None, "Jedlo", CategoryKind::Expense)),
        cat_op(
            2,
            d("2026-01-02"),
            book(),
            create(2, Some(cid(1)), "Dovozy", CategoryKind::Expense),
        ),
        cat_op(
            3,
            d("2026-01-03"),
            book(),
            create(3, Some(cid(2)), "Mrazené jedlo", CategoryKind::Expense),
        ),
        cat_op(
            4,
            d("2026-01-04"),
            book(),
            create(4, None, "Doprava", CategoryKind::Expense),
        ),
    ];
    CategoryTree::new(book()).apply_all(&ops).expect("vzorka")
}

#[test]
fn materializovana_cesta_obsahuje_predkov_a_seba() {
    let t = sample();
    let list = t.category(cid(3)).expect("list");
    assert_eq!(list.path, vec![cid(1), cid(2), cid(3)], "cesta od korena");
    assert_eq!(list.ancestors(), [cid(1), cid(2)], "predkovia bez seba");
    assert_eq!(list.depth(), 3, "koreň má hĺbku 1");
    assert_eq!(t.category(cid(1)).unwrap().path, vec![cid(1)]);
    assert_eq!(t.category(cid(1)).unwrap().depth(), 1);
}

#[test]
fn subtree_sa_nachyta_bez_rekurzie() {
    let t = sample();
    let mut sub = t.subtree_ids(cid(1));
    sub.sort_unstable();
    assert_eq!(sub, vec![cid(1), cid(2), cid(3)], "celá výdavková vetva");
    assert_eq!(t.subtree_ids(cid(2)), vec![cid(2), cid(3)]);
    assert_eq!(t.subtree_ids(cid(4)), vec![cid(4)], "surodenec nepatrí do podstromu");
    assert_eq!(t.subtree_height(cid(1)), 3, "výška podstromu");
    assert_eq!(t.subtree_height(cid(3)), 1, "list má výšku 1");
}

#[test]
fn move_prepocita_cesty_celeho_podstromu() {
    let moved = t_move(&sample(), cid(2), Some(cid(4)));
    assert_eq!(
        moved.category(cid(2)).unwrap().path,
        vec![cid(4), cid(2)],
        "presunutý uzol"
    );
    assert_eq!(
        moved.category(cid(3)).unwrap().path,
        vec![cid(4), cid(2), cid(3)],
        "potomok dedí nový prefix"
    );
    assert_eq!(moved.category(cid(2)).unwrap().parent, Some(cid(4)));
    let mut sub = moved.subtree_ids(cid(4));
    sub.sort_unstable();
    assert_eq!(sub, vec![cid(2), cid(3), cid(4)], "podstrom podľa novej štruktúry");
    assert!(
        moved.subtree_ids(cid(1)).is_empty() || moved.subtree_ids(cid(1)) == [cid(1)],
        "pôvodný rodič už nemá deti"
    );
    assert_eq!(
        moved.path_names(cid(3)),
        vec!["Doprava".to_string(), "Dovozy".to_string(), "Mrazené jedlo".to_string()],
        "názvy cesty sledujú presun"
    );
}

#[test]
fn move_pod_vlastneho_potomka_zamietnuty() {
    let r = sample().apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Move {
            category: cid(1),
            new_parent: Some(cid(3)),
        },
    ));
    assert_eq!(
        r.err(),
        Some(CategoryError::CycleProhibited {
            category: cid(1),
            new_parent: cid(3)
        }),
        "koreň pod svojho vnuka"
    );
    // Presun pod seba samého je tiež cyklus.
    let selfmove = sample().apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Move {
            category: cid(2),
            new_parent: Some(cid(2)),
        },
    ));
    assert_eq!(
        selfmove.err(),
        Some(CategoryError::CycleProhibited {
            category: cid(2),
            new_parent: cid(2)
        }),
        "kategoriu nemožno dať sama pod seba"
    );
    // Priamy potomok tiež.
    let r2 = sample().apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Move {
            category: cid(1),
            new_parent: Some(cid(2)),
        },
    ));
    assert!(matches!(
        r2.err(),
        Some(CategoryError::CycleProhibited { .. })
    ));
}

#[test]
fn move_na_koren_a_presun_na_to_iste_miesto_nezmeni_nic() {
    let t = sample();
    let to_root = t_move(&t, cid(2), None);
    assert_eq!(to_root.category(cid(2)).unwrap().parent, None);
    assert_eq!(to_root.category(cid(2)).unwrap().path, vec![cid(2)]);
    assert_eq!(
        to_root.category(cid(3)).unwrap().path,
        vec![cid(2), cid(3)],
        "presun na koren posunul aj vnuka"
    );
    // Presun „na to isté miesto“ štrukturovo nič nemení, ale **operácia bola
    // aplikovaná** — spotrebovala op_id, takže `last_op` musí stúpnuť. Keby
    // nerástla, idempotencia zápisu by sa nedala odlíšiť od nového zápisu.
    let same = t.apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Move {
            category: cid(2),
            new_parent: Some(cid(1)),
        },
    ))
    .expect("no-op presun");
    assert_eq!(same.categories(), t.categories(), "štruktúra aj názvy ostávajú");
    assert_eq!(same.last_op_id(), Some(5), "op_id spotrebovaná operácia");
}

#[test]
fn nazov_unikatny_medzi_surodencami_v_inej_vetve_je_volny() {
    let t = sample();
    let dup = t.apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        create(5, Some(cid(1)), "dovozy", CategoryKind::Expense),
    ));
    assert_eq!(
        dup.err(),
        Some(CategoryError::DuplicateName {
            parent: Some(cid(1)),
            name: "dovozy".to_string()
        }),
        "rovnaký rodič, rovnaký názov (case-insensitive)"
    );
    // Ten istý názov pod iným rodičom je v poriadku.
    let ok = t
        .apply(&cat_op(
            5,
            d("2026-02-01"),
            book(),
            create(5, Some(cid(4)), "Dovozy", CategoryKind::Expense),
        ))
        .expect("iná vetva");
    assert_eq!(ok.category_count(), 5);
}

#[test]
fn normalizacia_nazvu_zbrani_dvojnicovi() {
    let t = CategoryTree::new(book())
        .apply(&cat_op(
            1,
            d("2026-01-01"),
            book(),
            create(1, None, "  Jedlo   na   stôl ", CategoryKind::Expense),
        ))
        .expect("normalizácia");
    assert_eq!(t.category(cid(1)).unwrap().name, "Jedlo na stôl");
    let dup = t.apply(&cat_op(
        2,
        d("2026-01-02"),
        book(),
        create(2, None, "Jedlo na stôl", CategoryKind::Expense),
    ));
    assert!(matches!(
        dup.err(),
        Some(CategoryError::DuplicateName { .. })
    ));
    for bad in ["", "   ", "\u{1}nezvyčajné"] {
        let r = t.apply(&cat_op(2, d("2026-01-02"), book(), create(2, None, bad, CategoryKind::Expense)));
        assert!(r.is_err(), "názov {bad:?} musí byť odmietnutý");
    }
}

#[test]
fn strop_hlbky_plati_pri_vytvoreni_z_oboch_stran() {
    let mut t = CategoryTree::new(book());
    for level in 0..MAX_DEPTH {
        let parent = if level == 0 {
            None
        } else {
            Some(cid(level as u64))
        };
        t = t
            .apply(&cat_op(
                level as u64 + 1,
                d("2026-01-01"),
                book(),
                create(level as u64 + 1, parent, &format!("Úroveň {}", level + 1), CategoryKind::Expense),
            ))
            .unwrap_or_else(|e| panic!("hlbka {} musí prejsť: {e}", level + 1));
    }
    assert_eq!(t.category(cid(MAX_DEPTH as u64)).unwrap().depth(), MAX_DEPTH);
    let over = t.apply(&cat_op(
        MAX_DEPTH as u64 + 1,
        d("2026-02-01"),
        book(),
        create(
            MAX_DEPTH as u64 + 1,
            Some(cid(MAX_DEPTH as u64)),
            "O úroveň ďalej",
            CategoryKind::Expense,
        ),
    ));
    assert_eq!(
        over.err(),
        Some(CategoryError::MaxDepthExceeded {
            depth: MAX_DEPTH + 1,
            max: MAX_DEPTH
        }),
        "tesne nad stropom"
    );
}

#[test]
fn strop_hlbky_plati_aj_pre_presun_podstromu() {
    // Dva reťazce: `1→2→…→(MAX_DEPTH-1)` (výška MAX_DEPTH-1) a samostatný
    // `100→101`. Presun koreňa prvého reťazca pod `101` (hĺbka 2) by dal
    // hĺbku MAX_DEPTH+1 — musíme odmietnuť, hoci presúvaný uzol sám sa zmestí.
    let mut t = CategoryTree::new(book());
    for level in 0..(MAX_DEPTH - 1) {
        let parent = if level == 0 { None } else { Some(cid(level as u64)) };
        t = t
            .apply(&cat_op(
                level as u64 + 1,
                d("2026-01-01"),
                book(),
                create(level as u64 + 1, parent, &format!("Úroveň {}", level + 1), CategoryKind::Expense),
            ))
            .expect("reťazec pod strop");
    }
    t = t
        .apply(&cat_op(100, d("2026-01-02"), book(), create(100, None, "Cudzí koreň", CategoryKind::Expense)))
        .expect("cudzí koreň");
    t = t
        .apply(&cat_op(101, d("2026-01-03"), book(), create(101, Some(cid(100)), "Cudzí syn", CategoryKind::Expense)))
        .expect("cudzí syn");
    assert_eq!(t.subtree_height(cid(1)), MAX_DEPTH - 1, "výška presúvaného podstromu");

    let over = t.apply(&cat_op(
        102,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Move { category: cid(1), new_parent: Some(cid(101)) },
    ));
    assert_eq!(
        over.err(),
        Some(CategoryError::MaxDepthExceeded { depth: MAX_DEPTH + 1, max: MAX_DEPTH }),
        "presun musí zohľadniť výšku celého podstromu"
    );

    // Tesne pod stropom: ten istý reťazec pod `100` (hĺbka 1) = presne MAX_DEPTH.
    let legal = t.apply(&cat_op(
        102,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Move { category: cid(1), new_parent: Some(cid(100)) },
    ));
    assert!(legal.is_ok(), "tesne pod stropom musí prejsť: {:?}", legal.err());
    let l = legal.unwrap();
    assert_eq!(l.category(cid(MAX_DEPTH as u64 - 1)).unwrap().depth(), MAX_DEPTH);
    assert_eq!(l.category(cid(1)).unwrap().parent, Some(cid(100)));
}

#[test]
fn zmazanie_rodica_zamietnute_zmazanie_listu_povolene() {
    let t = sample();
    let r = t.apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        CategoryOpKind::Delete { category: cid(1) },
    ));
    assert_eq!(
        r.err(),
        Some(CategoryError::HasChildren {
            category: cid(1),
            children: 1
        }),
        "mazanie so synom by osirotil vnuka"
    );
    let ok = t
        .apply(&cat_op(
            5,
            d("2026-02-01"),
            book(),
            CategoryOpKind::Delete { category: cid(3) },
        ))
        .expect("list");
    assert_eq!(ok.category_count(), 3);
    assert!(ok.category(cid(3)).is_none());
    let gone = ok.apply(&cat_op(
        6,
        d("2026-02-02"),
        book(),
        CategoryOpKind::Delete { category: cid(3) },
    ));
    assert_eq!(
        gone.err(),
        Some(CategoryError::UnknownCategory {
            category: cid(3),
            book: book()
        })
    );
}

#[test]
fn druh_dedi_od_rodica() {
    let t = sample();
    let r = t.apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        create(5, Some(cid(1)), "Mzda", CategoryKind::Income),
    ));
    assert_eq!(
        r.err(),
        Some(CategoryError::KindMismatch {
            category: cid(5),
            parent: cid(1),
            parent_kind: CategoryKind::Expense,
            kind: CategoryKind::Income
        }),
        "príjem pod výdavkovou vetvou"
    );
    // Presun výdavkovej vetvy pod príjmový koreň tiež.
    let mut with_income = t
        .apply(&cat_op(
            5,
            d("2026-02-01"),
            book(),
            create(5, None, "Príjmy", CategoryKind::Income),
        ))
        .expect("príjmový koreň");
    with_income = with_income
        .apply(&cat_op(
            6,
            d("2026-02-02"),
            book(),
            create(6, Some(cid(5)), "Mzda", CategoryKind::Income),
        ))
        .expect("príjmová vetva");
    let r2 = with_income.apply(&cat_op(
        7,
        d("2026-02-03"),
        book(),
        CategoryOpKind::Move {
            category: cid(1),
            new_parent: Some(cid(5)),
        },
    ));
    assert!(matches!(
        r2.err(),
        Some(CategoryError::KindMismatch { .. })
    ));
    // Koreň môže byť jakýkoľvek druh.
    assert_eq!(with_income.category(cid(5)).unwrap().kind, CategoryKind::Income);
    assert_eq!(CategoryKind::from_name("Príjem"), Some(CategoryKind::Income));
    assert_eq!(CategoryKind::from_name("náhodne"), None);
}

#[test]
fn dva_prechody_tou_istou_postupnostou_daju_ten_isty_strom() {
    let ops = vec![
        cat_op(1, d("2026-01-01"), book(), create(1, None, "Jedlo", CategoryKind::Expense)),
        cat_op(
            2,
            d("2026-01-02"),
            book(),
            create(2, Some(cid(1)), "Dovozy", CategoryKind::Expense),
        ),
        cat_op(
            3,
            d("2026-01-03"),
            book(),
            create(3, Some(cid(2)), "Mrazené jedlo", CategoryKind::Expense),
        ),
        cat_op(
            4,
            d("2026-01-04"),
            book(),
            CategoryOpKind::Move {
                category: cid(2),
                new_parent: None,
            },
        ),
        cat_op(
            5,
            d("2026-01-05"),
            book(),
            CategoryOpKind::Rename {
                category: cid(2),
                name: "Dovoz".to_string(),
            },
        ),
    ];
    let a = CategoryTree::new(book()).apply_all(&ops).expect("prechod A");
    let b = CategoryTree::new(book()).apply_all(&ops).expect("prechod B");
    assert_eq!(a, b, "dva nezávislé prechody musia byť identické (D-35)");
    assert_eq!(a.last_op_id(), Some(5));
}

#[test]
fn zla_obalka_a_netracia_operacia() {
    let t = sample();
    let wrong_book = t.apply(&cat_op(
        5,
        d("2026-02-01"),
        BookId(7),
        create(5, None, "Iná kniha", CategoryKind::Expense),
    ));
    assert_eq!(
        wrong_book.err(),
        Some(CategoryError::BookMismatch {
            expected: book(),
            got: BookId(7)
        })
    );
    let stale = t.apply(&cat_op(
        4,
        d("2026-02-01"),
        book(),
        create(9, None, "Zaostalá", CategoryKind::Expense),
    ));
    assert_eq!(
        stale.err(),
        Some(CategoryError::NonMonotonicOp {
            previous: 4,
            got: 4
        }),
        "op_id sa nesmie opakovať"
    );
    let taken = t.apply(&cat_op(
        5,
        d("2026-02-01"),
        book(),
        create(1, None, "Nový", CategoryKind::Expense),
    ));
    assert_eq!(
        taken.err(),
        Some(CategoryError::CategoryIdTaken {
            category: cid(1),
            book: book()
        }),
        "ID nesie operácia, doména ho neprezgeneruje"
    );
    // apply_all povie, ktorá operácia v poradí zlyhala.
    let partial = CategoryTree::new(book()).apply_all(&[
        cat_op(1, d("2026-01-01"), book(), create(1, None, "Ok", CategoryKind::Expense)),
        cat_op(2, d("2026-01-02"), book(), create(2, Some(cid(8)), "Chýbajúci rodič", CategoryKind::Expense)),
    ]);
    let e: ApplyCategoriesError = partial.expect_err("zlyhanie postupnosti");
    assert_eq!((e.index, e.source), (1, CategoryError::UnknownCategory { category: cid(8), book: book() }));
}

#[test]
fn nazvy_cesty_sa_nespajaju_oddelovacom() {
    // Názov môže obsahovať `:` — to nie sú dve kategórie, ale jedna.
    let t = CategoryTree::new(book())
        .apply(&cat_op(
            1,
            d("2026-01-01"),
            book(),
            create(1, None, "Doprava:Palivo", CategoryKind::Expense),
        ))
        .expect("názov s dvojbodkou");
    assert_eq!(t.category_count(), 1, "dvojbodka v názovom neznamená úroveň");
    assert_eq!(t.path_names(cid(1)), vec!["Doprava:Palivo".to_string()]);
    assert_eq!(t.category(cid(99)).map(|c| c.name.clone()), None);
    assert!(t.path_names(cid(99)).is_empty());
}

/// Pomocník: presun a hard-fail, ak by operácia neprešla.
fn t_move(t: &CategoryTree, category: CategoryId, new_parent: Option<CategoryId>) -> CategoryTree {
    let next = t.last_op_id().unwrap_or(0) + 1;
    t.apply(&cat_op(
        next,
        d("2026-03-01"),
        book(),
        CategoryOpKind::Move {
            category,
            new_parent,
        },
    ))
    .expect("presun")
}
