//! Príjemcovia (MYHSN-80 / F18e) — rez 2a: vzory a keyset stránkovanie.
//!
//! Testy sú písané tak, aby každá invarianta mala svoj test a hranica bola
//! testovaná z oboch strán. Dôvod: D-43 a D-46 ukázali, že chyby tohto modulu
//! sú takmer vždy o hranici, nie o hlavnej ceste.

use finance::{
    payee_op, ApplyPayeesError, BookId, Date, Payee, PayeeBook, PayeeDraft, PayeeError, PayeeId,
    PayeeOpKind, MAX_PAGE_SIZE, MAX_PATTERN_CHARS,
};

fn book() -> BookId {
    BookId(1)
}

fn d(iso: &str) -> Date {
    Date::from_iso(iso).unwrap()
}

fn pid(n: u64) -> PayeeId {
    PayeeId(n)
}

fn create(id: u64, name: &str) -> PayeeOpKind {
    PayeeOpKind::Create(PayeeDraft {
        id: pid(id),
        name: name.to_string(),
    })
}

/// Sedem príjemcov v poradí, ktoré **nezodpovedá** abecednému poradiu — aby
/// sortovanie nemohlo náhodou vychádzať z poradia vektora.
fn sample() -> PayeeBook {
    let names = [
        "Pekáreň U Bedárov",
        "auto servis Novák",
        "Internet",
        "bazar",
        "Zelenina",
        "Elektrina",
        "Doprava",
    ];
    let ops: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, n)| payee_op(i as u64 + 1, d("2026-01-01"), book(), create(i as u64 + 1, n)))
        .collect();
    PayeeBook::new(book()).apply_all(&ops).expect("vzorka")
}

#[test]
fn vzor_hviezdka_a_pytajnik_paria_co_maju() {
    let t = sample();
    let hits = t.find("*e*", None, 10, false).expect("vzor").items;
    assert_eq!(hits.len(), 5, "päť mien obsahuje e (case-insensitive)");
    let exact = t.find("Internet", None, 10, false).expect("presný").items;
    assert_eq!(exact.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["Internet"]);
    // `?` je práve jeden znak.
    let one = t.find("bazar", None, 10, false).expect("bazar");
    assert_eq!(one.items.len(), 1);
    let q = t.find("baza?", None, 10, false).expect("baza?");
    assert_eq!(q.items.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["bazar"]);
    let none = t.find("bazar?", None, 10, false).expect("bazar?");
    assert!(none.items.is_empty(), "šiesty znak nigde nie je");
}

#[test]
fn vzor_pari_na_normalizovanom_kluci() {
    let t = PayeeBook::new(book())
        .apply_all(&[
            payee_op(1, d("2026-01-01"), book(), create(1, "A   B")),
            payee_op(2, d("2026-01-01"), book(), create(2, "A  xx  B")),
        ])
        .expect("dva názvy");
    // `?` počíta združenú medzeru ako jeden znak — to je dôsledok matchu na
    // normalizovanom kľúči a musí to byť testované, nie len napísané.
    let hits = t.find("a?b", None, 10, false).expect("a?b").items;
    assert_eq!(hits.len(), 1, "po normalizácii je medzi jeden znak, druhý názov má tri");
    assert_eq!(hits[0].name, "A B", "názov sa ukladá so združenými biele, match je case-insensitive cez kľúč");
    // „A  xx  B“ sa ukladá ako „A xx B“, teda kľúč je „a xx b“ — medzi a a b
    // sú štyri znaky (medzera, x, x, medzera). `?` je presne jeden znak,
    // preto parí „a????b“ a nie kratšie. Počet znakov si overujeme testom,
    // nie odhadom: tri predchádzajúce odhady v tomto teste boli zlé.
    assert!(t.find("a????b", None, 10, false).expect("a????b").items.iter().any(|p| p.name == "A xx B"),
        "štyri znaky medzi parí druhý názov");
    assert!(t.find("a???b", None, 10, false).expect("a???b").items.is_empty(),
        "tri znaky medzi neparia nič");
    // Duplicitný názov po normalizácii nesmie vzniknúť.
    let dup = t.apply(&payee_op(4, d("2026-01-02"), book(), create(4, "  A  B  ")));
    assert_eq!(
        dup.err(),
        Some(PayeeError::DuplicateName { name: "a b".to_string() }),
        "normalizovaný kľúč rozhoduje, nie pôvodný reťazec"
    );
}

#[test]
fn escape_speduje_meta_znaky() {
    let t = PayeeBook::new(book())
        .apply_all(&[
            payee_op(1, d("2026-01-01"), book(), create(1, "50% zľava")),
            payee_op(2, d("2026-01-01"), book(), create(2, "500 zľava")),
        ])
        .expect("mená s percentom");
    let hits = t.find("50\\%*", None, 10, false).expect("escape").items;
    assert_eq!(hits.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["50% zľava"]);
    // Bez escapeu by `%` bol literál a `*` to taktiež parí — rozdiel je v
    // tom, že `*` je meta; testujeme práve meta znak.
    let star = t.find("50\\*", None, 10, false).expect("hviezdka ako literál");
    assert!(star.items.is_empty(), "žiadne meno nezaína „50*“");
}

#[test]
fn prazdny_vzor_vracia_vsetkych_a_chybny_vzor_zamietnuty() {
    let t = sample();
    let all = t.find("", None, 100, false).expect("prázdny vzor");
    assert_eq!(all.items.len(), 7);
    assert!(all.next.is_none(), "všetko sa zmestilo do jednej strany");

    let dangling = t.find("abc\\", None, 10, false);
    assert_eq!(dangling.err(), Some(PayeeError::PatternDanglingEscape { at: 3 }));
    let long = "x".repeat(MAX_PATTERN_CHARS + 1);
    let e: PayeeError = t.find(&long, None, 10, false).expect_err("dlhý vzor");
    assert_eq!(
        e,
        PayeeError::PatternTooLong {
            got: MAX_PATTERN_CHARS + 1,
            max: MAX_PATTERN_CHARS
        }
    );
    // tesne pod stropom musí prejsť
    let ok = "y".repeat(MAX_PATTERN_CHARS);
    assert!(t.find(&ok, None, 10, false).is_ok(), "tesne pod stropom");
}

#[test]
fn keyset_bez_duplikatov_a_bez_medzier() {
    let t = sample();
    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<finance::Cursor> = None;
    let mut pages = 0;
    loop {
        let page = t
            .find("", cursor.as_ref(), 3, false)
            .expect("strana");
        pages += 1;
        assert!(page.items.len() <= 3, "strana nepresiahne limit");
        for p in &page.items {
            assert!(!seen.contains(&p.name), "duplicitný záznam: {}", p.name);
            seen.push(p.name.clone());
        }
        match page.next {
            Some(c) => cursor = Some(c),
            None => break,
        }
        assert!(pages < 20, "stránkovanie nekončí");
    }
    assert_eq!(pages, 3, "7 záznamov po 3 = 3 strany (3+3+1)");
    assert_eq!(seen.len(), 7, "každý záznam práve raz");
    // Usporiadanie je podľa normalizovaného kľúča, nie podľa vloženia.
    assert_eq!(
        seen.first().map(String::as_str),
        Some("auto servis Novák"),
        "lowercase kľúč radí „auto…“ pred „bazar“"
    );
}

#[test]
fn keyset_neprekvapi_vlozenim_medzi_stranami() {
    let t = sample();
    let p1 = t.find("", None, 3, false).expect("strana 1");
    let cursor = p1.next.clone().expect("kurzor");
    // Vloženie záznamu, ktorý sa radí PRED kurzor, nesmie zmeniť ďalšiu
    // stranu — keyset nesľubuje snapshot, sľubuje žiadne duplicity.
    let grown = t
        .apply(&payee_op(8, d("2026-02-01"), book(), create(8, "Aaa")))
        .expect("vloženie pred kurzor");
    let p2_old = t.find("", Some(&cursor), 3, false).expect("strana 2 zo starej knihy");
    let p2_new = grown.find("", Some(&cursor), 3, false).expect("strana 2 z novej knihy");
    assert_eq!(p2_old.items, p2_new.items, "nový záznam pred kurzorom sa neobjaví");
    assert_eq!(p2_new.items.len(), 3);
    // Ale v prvnej strane už je — teda nič sa nestratilo, len sa to neradí
    // do strany, ktorá už bola posunutá.
    let first = grown.find("", None, 3, false).expect("strana 1 novej knihy");
    assert_eq!(first.items[0].name, "Aaa");
}

#[test]
fn limit_hranice_z_oboch_stran() {
    let t = sample();
    assert_eq!(t.find("", None, 0, false).err(), Some(PayeeError::LimitZero));
    assert_eq!(
        t.find("", None, MAX_PAGE_SIZE + 1, false).err(),
        Some(PayeeError::LimitTooLarge {
            got: MAX_PAGE_SIZE + 1,
            max: MAX_PAGE_SIZE
        })
    );
    assert_eq!(t.find("", None, MAX_PAGE_SIZE, false).expect("tesne pod stropom").items.len(), 7);
}

#[test]
fn archivovany_sa_neukazuje_kym_si_ho_nevyziadas() {
    let t = sample()
        .apply(&payee_op(8, d("2026-02-01"), book(), PayeeOpKind::Archive { payee: pid(1) }))
        .expect("archivácia");
    let visible = t.find("*", None, 100, false).expect("bez archívu");
    assert_eq!(visible.items.len(), 6);
    assert!(visible.items.iter().all(|p| p.id != pid(1)));
    let with_arch = t.find("*", None, 100, true).expect("s archívom");
    assert_eq!(with_arch.items.len(), 7);
    assert!(with_arch.items.iter().any(|p| p.id == pid(1) && p.archived));
    // Archivácia je idempotentná a napriek tomu spotrebuje op_id.
    let again = t
        .apply(&payee_op(9, d("2026-02-02"), book(), PayeeOpKind::Archive { payee: pid(1) }))
        .expect("druhá archivácia");
    assert_eq!(again.payees(), t.payees(), "druhý raz štruktúrovo nič");
    assert_eq!(again.last_op_id(), Some(9), "op_id spotrebovaná");
    let back = again
        .apply(&payee_op(10, d("2026-02-03"), book(), PayeeOpKind::Unarchive { payee: pid(1) }))
        .expect("odarchivovanie");
    assert!(!back.payee(pid(1)).unwrap().archived);
    let unknown = back.apply(&payee_op(
        11,
        d("2026-02-04"),
        book(),
        PayeeOpKind::Archive { payee: pid(99) },
    ));
    assert_eq!(
        unknown.err(),
        Some(PayeeError::UnknownPayee { payee: pid(99), book: book() })
    );
}

#[test]
fn vzor_neni_entita_a_nemeni_stav() {
    // Karta WI 56: „vzory príjemcov sú hľadané operácie, nie samostatná
    // entita“. Test uzamyká, že hľadanie nezanechá stopu.
    let t = sample();
    let before = t.clone();
    for pat in ["*", "auto*", "b?zar", ""] {
        let _ = t.find(pat, None, 100, true).expect("hľadanie");
    }
    assert_eq!(t, before, "hľadanie nesmie meniť knihu");
    assert_eq!(t.payee_count(), 7, "ani počet, ani posledná operácia");
    assert_eq!(t.last_op_id(), Some(7));
}

#[test]
fn sortovanie_nezavisi_na_poradi_vlozenia() {
    let names = ["Zelenina", "Elektrina", "auto servis", "bazar"];
    let forward = PayeeBook::new(book())
        .apply_all(
            &names
                .iter()
                .enumerate()
                .map(|(i, n)| payee_op(i as u64 + 1, d("2026-01-01"), book(), create(i as u64 + 1, n)))
                .collect::<Vec<_>>(),
        )
        .expect("dopredu");
    let backward = PayeeBook::new(book())
        .apply_all(
            &names
                .iter()
                .rev()
                .enumerate()
                .map(|(i, n)| {
                    // op_id musia rásť (D-35); obrátené je iba poradie mien
                    let k = i as u64 + 1;
                    payee_op(k, d("2026-01-01"), book(), create(k, n))
                })
                .collect::<Vec<_>>(),
        )
        .expect("spätky");
    let a: Vec<String> = forward.find("", None, 10, false).unwrap().items.iter().map(|p| p.name.clone()).collect();
    let b: Vec<String> = backward.find("", None, 10, false).unwrap().items.iter().map(|p| p.name.clone()).collect();
    assert_eq!(a, b, "výsledok hľadania je funkcia množiny, nie histórie vkládania");
}

#[test]
fn zla_obalka_a_zly_poradok() {
    let t = sample();
    assert_eq!(
        t.apply(&payee_op(8, d("2026-02-01"), BookId(7), create(8, "Iná kniha"))).err(),
        Some(PayeeError::BookMismatch { expected: book(), got: BookId(7) })
    );
    assert_eq!(
        t.apply(&payee_op(7, d("2026-02-01"), book(), create(8, "Zaostalá"))).err(),
        Some(PayeeError::NonMonotonicOp { previous: 7, got: 7 })
    );
    assert_eq!(
        t.apply(&payee_op(8, d("2026-02-01"), book(), create(1, "Obsadené ID"))).err(),
        Some(PayeeError::PayeeIdTaken { payee: pid(1), book: book() })
    );
    let partial = PayeeBook::new(book()).apply_all(&[
        payee_op(1, d("2026-01-01"), book(), create(1, "Ok")),
        payee_op(2, d("2026-01-02"), book(), PayeeOpKind::Rename { payee: pid(9), name: "X".into() }),
    ]);
    let e: ApplyPayeesError = partial.expect_err("zlyhanie v poradí");
    assert_eq!((e.index, e.source), (1, PayeeError::UnknownPayee { payee: pid(9), book: book() }));
}

#[test]
fn dva_prechody_tou_istou_postupnostou_daju_ten_isty_vysledok() {
    let ops = vec![
        payee_op(1, d("2026-01-01"), book(), create(1, "Pekáreň")),
        payee_op(2, d("2026-01-02"), book(), create(2, "Bazar")),
        payee_op(3, d("2026-01-03"), book(), PayeeOpKind::Rename { payee: pid(2), name: "Bazár".into() }),
        payee_op(4, d("2026-01-04"), book(), PayeeOpKind::Archive { payee: pid(1) }),
        payee_op(5, d("2026-01-05"), book(), PayeeOpKind::Delete { payee: pid(2) }),
    ];
    let a = PayeeBook::new(book()).apply_all(&ops).expect("prechod A");
    let b = PayeeBook::new(book()).apply_all(&ops).expect("prechod B");
    assert_eq!(a, b, "dva nezávislé prechody musia byť identické (D-35)");
    assert_eq!(a.payee_count(), 1);
    assert_eq!(a.last_op_id(), Some(5));
    let p: Vec<Payee> = a.find("*", None, 10, true).unwrap().items;
    assert_eq!(p.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), vec!["Pekáreň"]);
}
