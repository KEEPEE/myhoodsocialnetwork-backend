// MYHSN-72: job `test-light` kompiluje celú zostavu s `--no-default-features`,
// v ktorej je `modules::finance` von (`modules/mod.rs:47`). Bez tohto gate by sa
// táto binárka v light builde **nekompilovala** a tvárila by sa, že testy sú.
#![cfg(feature = "module-finance")]
//! **WI 316 (D-127):** jediná stráž klientských chybových obálok.
//!
//! Pred touto kartou existovali **dve kópie doktríny v dvoch súboroch** a
//! každá strážila len polovicu (N2 z verdiktu #3938):
//!  * `finance_wi312_mmex_commit_error_envelope.rs`
//!    (`wi312_straz_d127_commit_obalka_per_kod`) tvrdil `!error.contains(code)`
//!    (0×) a zakazoval `modul: ` / `brána: ` / `tvar: `,
//!  * `finance_wi310_contracts_attachments_undo.rs`
//!    (`wi310_straz_undo_error_obalka_d127_bez_duplikacie_a_modul_prefixu`)
//!    tvrdil `!error.starts_with("{kod}: ")` a `count <= 1`.
//!
//! Ani jedno z nich neplatilo pre obe rodiny: 23 z 45 kódovaných obálok na
//! `origin/main` majú menovitý kód v `error` **práve raz** a je to transportný
//! prefix `REJECT_CODES` (`invoices.rs:231-235` → `rest_accounts.rs:1201-1204`),
//! takže wi312 pravidlo by ich zavrhlo; naopak wi310 pravidlo by pustilo
//! obálku s kódom dvakrát, ak by ho wrapper nepridal na začiatok.
//!
//! Táto karta zlúčila doktrínu do jedného miesta
//! ([`node::modules::finance::error_envelope`]) a stráž teraz prejde
//! **všetky kódované obálky kontraktu naraz** — meraný rozsah, nie odhad.
//!
//! # Výstupná podmienka (D-74)
//!
//! Stráž je menovaná v `script:` jobu `contracts` v `.gitlab-ci.yml` filterom
//! `-- wi316_`. **Každý test v tomto súbore preto MUSÍ mať názov začínajúci
//! `wi316_`** — inak ho filter preskočí, `test result` ukáže `N filtered out`
//! a stráž netvrdí nič. Poistku drží test
//! [`wi316_straz_filter_nesmie_preskocit_žiaden_test`], ktorý si prečíta
//! vlastný zdroj.

use node::modules::finance::error_envelope::{
    client_detail, envelope_violations, import_envelope_violations, schema_shaped,
    strip_internal_prefixes, RULE_CODE_DUPLICATED, RULE_CODE_NOT_HEAD, RULE_INTERNAL_PREFIX,
    SCHEMA_FALLBACK, STAGE_PREFIXES, STORE_ERROR_PREFIXES,
};
use node::store::StoreError;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Interné prefixy, ktoré nesmie niesť žiadna fixtúra — jedna konštanta
/// helpera, nie zoznam, ktorý by si stráž vedela vlastnú.
fn interné_prefixy() -> impl Iterator<Item = &'static str> {
    STAGE_PREFIXES.iter().chain(STORE_ERROR_PREFIXES.iter()).copied()
}

fn kontrakt() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/finance")
}

/// Nájdi všetky **kódované chybové obálky** v kontrakte — rekurzívne, cez
/// celý strom `contracts/finance/`, nie len importové súbory. Súbory sa
/// nepomenúvajú ručne (D-69 ich píše golden test) a M2 ich vo WI 321
/// premenováva na konvenciu `error_*` — preto stráž nepredpokladá meno ani
/// lokalitu, len tvar `{ "code": …, "error": … }`.
fn fixtúry(dir: &Path, out: &mut Vec<(String, String, String)>) {
    for entry in std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("adresár kontraktov {} : {e}", dir.display()))
    {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            fixtúry(&path, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!("{} sa nedá prečítať: {e}", path.display())
        });
        let v: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{} nie je platné JSON: {e}", path.display()));
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let code = v.get("code").and_then(Value::as_str);
        let error = v.get("error").and_then(Value::as_str);
        match (code, error) {
            (Some(c), Some(e)) => out.push((name, c.to_string(), e.to_string())),
            // Názov `error_*` sľubuje chybovú obálku. Ak ju súbor neobsahuje,
            // je to defekt — premenované meno bez obsahu by sa tvárilo,
            // že je coverované.
            _ => {
                assert!(
                    !name.starts_with("error_"),
                    "fixtúra {name} má názov error_*, ale kľúče `code`/`error`"
                );
            }
        }
    }
}

/// **Jediná stráž cez celý kontrakt.** Pre každú kódovanú obálku overí
/// doktrínu D-127 ako jeden predikát ([`envelope_violations`]) a navyše
/// explicitne rozlíši 0× / 1× / ≥2× výskyt kódu, aby z nej nemohol uniknúť
/// ani transport (1×, N5) ani duplicita (≥2×, defekt).
#[test]
fn wi316_straz_d127_všetky_fixtúrne_obálky() {
    let mut obálky = Vec::new();
    fixtúry(&kontrakt(), &mut obálky);
    // Nevacuová stráž: na `origin/main` je 45 kódovaných obálok (22× kód 0×,
    // 23× kód 1× ako hlavička). Pokles pod 40 znamená, že niekto fixtúry
    // zmazal alebo presunul mimo kontrakt — a stráž by mlčala.
    assert!(
        obálky.len() >= 40,
        "stráž nenašla dost kódovaných obálok ({}), kontrakt sa zmenil mimo túto kartu",
        obálky.len()
    );

    let mut nulaty = 0usize;
    let mut raz = 0usize;
    let mut porušenia = Vec::new();
    for (subor, code, error) in &obálky {
        let v = envelope_violations(code, error);
        if !v.is_empty() {
            porušenia.push(format!("{subor} [{code}] {v:?} :: {error}"));
        }
        match error.matches(code.as_str()).count() {
            0 => nulaty += 1,
            1 => {
                // 1× je legitímny transport IBA ako hlavička `{code}: ` —
                // to už drží RULE_CODE_NOT_HEAD vyššie. Tu len počítame.
                raz += 1;
            }
            n => panic!("fixtúra {subor}: kód `{code}` sa opakuje {n}× — {error}"),
        }
    }
    assert!(
        porušenia.is_empty(),
        "D-127 porušené v {}/{} obálkach kontraktu:\n{}",
        porušenia.len(),
        obálky.len(),
        porušenia.join("\n")
    );
    // Žiadna fixtúra nesie interný prefix — a stráž berie zoznam z helpera,
    // takže pridanie nového Display-prefixu do helpera automaticky rozšíri
    // aj túto stráž.
    for p in interné_prefixy() {
        assert!(
            obálky.iter().all(|(_, _, e)| !e.contains(p)),
            "fixtúra nesie interný prefix {p:?}"
        );
    }
    // Dôkaz priamo v trace jobu `contracts`: stráž prešla obe rodiny, nie
    // jednu, a koľko obálok skutočne videla.
    println!(
        "wi316 straz: overenych obalok = {}, kod 0x = {}, kod 1x (transport) = {}, internych prefixov = 0",
        obálky.len(),
        nulaty,
        raz
    );
}

/// **N1 z verdiktu #3938:** wrapper orezával len `modul: ` (+ `SQLite: `
/// pri commite). `StoreError::Display` pripája **celú rodinu** prefixov
/// (`store.rs:673-677`) a fallback `import_failed_rolled_back` nemá etapu,
/// takže interný prefix išiel priamo na klienta.
///
/// Test je preto na **celú rodinu**, nie na jeden prefix: každý člen
/// rodiny sa konštruuje ako skutočný `StoreError` (nie ako vymyslený
/// reťazec), oreže sa tým istým krokom, ktorý volajú wrappery, a nesmie
/// v ňom ostať žiadny interný prefix.
#[test]
fn wi316_straz_n1_rodina_prefixov_nesmie_vojst_do_obálky() {
    // Skutočný SQLite error, nie vymyslený `ErrorInfo`: kolízia UNIQUE
    // constraint je presne to, čo import dvíha pri konflikte s existujúci-
    // mi dátami, a `StoreError::Sql` z neho ide tou istou cestou ako v BE.
    let conn = rusqlite::Connection::open_in_memory().expect("in-memory SQLite");
    conn.execute_batch(
        "CREATE TABLE fin_transaction (book_id INTEGER NOT NULL, tx_id INTEGER NOT NULL, \
         UNIQUE (book_id, tx_id));",
    )
    .expect("DDL");
    conn.execute("INSERT INTO fin_transaction VALUES (1, 1)", [])
        .expect("prvá vložka");
    let sqlite = conn
        .execute("INSERT INTO fin_transaction VALUES (1, 1)", [])
        .expect_err("druhá vložka musí kolidovať");
    // (nazov, StoreError, kód ktorý vyberie ihla wrapperu, očakávaný detail)
    // `import_failed_rolled_back` je fallback — nema etapu, preto je to
    // priechod celej rodiny na klienta.
    let prípady: Vec<(&str, StoreError, &str, &str)> = vec![
        (
            "I/O",
            StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No such file or directory (os error 2)",
            )),
            "import_failed_rolled_back",
            "No such file or directory (os error 2)",
        ),
        (
            "IndexMismatch",
            StoreError::IndexMismatch {
                reason: "hash nesedi s poziciou",
            },
            "import_failed_rolled_back",
            "hash nesedi s poziciou",
        ),
        (
            "NotEnvelope",
            StoreError::NotEnvelope(myhsn_core::record::EnvelopeError::BadFormatVersion {
                got: 9,
            }),
            "import_failed_rolled_back",
            "BadFormatVersion { got: 9 }",
        ),
        (
            // **WI 326:** tento riadok menil N1 a očakával, že sa zachová
            // celá veta — lenže tou vetou bol `UNIQUE constraint failed:
            // fin_transaction.book_id`, teda meno tabuľky a stĺpcov. Orezať
            // prefix a ponechať telo znamenalo odhaliť chorobu a nechať jej
            // príznak. Očakávanie je teraz poistka z helpera; klientsku vetu
            // píše wrapper, ktorý pozná význam konfliktu (`mmex_import.rs`).
            "SQLite",
            StoreError::Sql(sqlite),
            "import_conflict_with_existing_data",
            SCHEMA_FALLBACK,
        ),
    ];
    for (názov, err, očakávaný_kod, očakávaný_detail) in prípady {
        let raw = err.to_string();
        // Prefix, ktorého únik karta menuje menovite, musí na vstupe reálne
        // byť — inak test nič nedokazuje (merané: každý člen rodiny ho naozaj
        // dvíha, `store.rs:673-677`).
        assert!(
            interné_prefixy().any(|p| raw.starts_with(p)),
            "prípad {názov}: vstup {raw:?} nezačína interným prefixom — \
             test by nič nedokazoval"
        );
        let detail = client_detail(očakávaný_kod, &raw);
        assert!(
            detail.starts_with(očakávaný_detail),
            "{názov}: informatívna veta musí zostať celá (D-37). vstup {raw:?} → {detail:?}"
        );
        for p in interné_prefixy() {
            assert!(
                !detail.contains(p),
                "N1: {názov} púšťa interný prefix {p:?} do obálky: vstup {raw:?} → {detail:?}"
            );
        }
        // **WI 326:** druhá polovica N1 — nestačí, aby prefix nevyšiel,
        // nesmie vyjsť ani to, čo prefix niesol v sebe.
        assert!(
            !schema_shaped(&detail),
            "WI 326: {názov} púšťa internú schému do obálky: vstup {raw:?} → {detail:?}"
        );
        assert!(
            import_envelope_violations(očakávaný_kod, &detail).is_empty(),
            "D-127 import rodina: {názov} :: {detail:?}"
        );
    }
    // Konkrétny únik z karty: `I/O: ` cez fallback.
    let io = StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "No such file or directory (os error 2)",
    ));
    let detail = client_detail("import_failed_rolled_back", &io.to_string());
    assert!(
        !detail.contains("I/O: "),
        "fallback import_failed_rolled_back prepustil I/O: → {detail}"
    );
}

/// **N5 (nesúhlas s M2, rozhodnutý meraním):** `invoices.rs:231-235` skladá
/// `{code}: {key} musi byt cele cislo` a `REJECT_CODES`
/// (`rest_accounts.rs:1201-1204`) na tejto hlavičke stavia mapovanie
/// `(400, invoice_amount)`. `reject()` preto používa z helpera LEN
/// [`strip_internal_prefixes`] — hlavička MUSÍ zostať. Na druhej strane
/// duplicita, ktorú spôsobil wrapper, zmiznúť musí.
#[test]
fn wi316_straz_n5_transport_1x_zostáva_duplicita_2x_mizne() {
    let transport = "invoice_amount: amount_minor musi byt cele cislo";
    assert_eq!(
        strip_internal_prefixes(transport),
        transport,
        "helper nesmie zahodiť prefix, ak sa kód vyskytuje práve raz — \
         inak by „oprava“ rozbila mapovanie REJECT_CODES"
    );
    assert!(
        envelope_violations("invoice_amount", transport).is_empty(),
        "transport 1× musí doktrína pripustiť, inak sa rozbije REJECT_CODES"
    );
    // Importová rodina je striktnejšia — tam kód menuje pole `code`.
    assert!(
        !import_envelope_violations("invoice_amount", transport).is_empty(),
        "import rodina musí trvať 0×"
    );
    // Duplicita, ktorú spôsobil wrapper (merané vo WI 311):
    let duplicita = "import_batch_not_found: modul: import_batch_not_found: davka neexistuje";
    let v = envelope_violations("import_batch_not_found", duplicita);
    assert!(
        v.contains(&RULE_INTERNAL_PREFIX) && v.contains(&RULE_CODE_DUPLICATED),
        "stará obálka musí doktrína chytiť v oboch poloviach: {v:?}"
    );
    // Kód voľne uprostred vety nie je ani transport, ani duplicita.
    assert_eq!(
        envelope_violations("txn_not_found", "pozri txn_not_found v logu"),
        vec![RULE_CODE_NOT_HEAD]
    );
}

/// Orezávanie musí strhnúť interné prefixy a head kódu, ale **nesmie
/// ušknúť informatívnu vetu** — hlavička brány (`split_sum_mismatch: …`,
/// `duplicate_name: …`) je jediný prenášač informácie (rozhodnutie ownera
/// vo WI 258). Vstupy sú presne to, čo wrapper dostane: `sql_err(format!(
/// "tvar: {reason}"))` → `StoreError::ModuleFailure` → Display pripojí
/// `modul: ` (`store.rs:713`).
#[test]
fn wi316_straz_orezávanie_zachováva_hlavičku_brany_a_orezáva_head_kódu() {
    let očakávania: Vec<(&str, &str, &str, &str)> = vec![
        (
            "commit/split",
            "modul: brána: split_sum_mismatch: súčet riadkov 4000 nesedí so sumou 5000",
            "import_split_sum_mismatch",
            "split_sum_mismatch: súčet riadkov 4000 nesedí so sumou 5000",
        ),
        (
            "commit/tvar",
            "modul: tvar: op nema kľúč book_id",
            "import_op_shape_rejected",
            "op nema kľúč book_id",
        ),
        (
            "commit/brána",
            "modul: brána: duplicate_name: účet s názvom „Raz“ už v knihe existuje",
            "import_op_gate_rejected",
            "duplicate_name: účet s názvom „Raz“ už v knihe existuje",
        ),
        (
            "commit/knižnica",
            "modul: book_not_found: kniha neexistuje",
            "book_not_found",
            "kniha neexistuje",
        ),
        (
            "undo/dávka",
            "modul: import_batch_not_found: davka 11111111-1111-4111-8111-111111111111 v knihe neexistuje",
            "import_batch_not_found",
            "davka 11111111-1111-4111-8111-111111111111 v knihe neexistuje",
        ),
        (
            "undo/brána",
            "modul: brána: duplicate_name: účet už v knihe existuje",
            "import_op_gate_rejected",
            "duplicate_name: účet už v knihe existuje",
        ),
    ];
    for (prípad, raw, kód, detail) in očakávania {
        let got = client_detail(kód, raw);
        assert_eq!(got, detail, "{prípad}: orezávanie zmenilo informatívnu vetu");
        assert!(
            import_envelope_violations(kód, &got).is_empty(),
            "{prípad}: obálka porušuje D-127: {got}"
        );
    }
}

/// **WI 326 — trieda, ktorú predchádzajúca stráž vidieť nemohla.**
/// `wi316_straz_d127_všetky_fixtúrne_obálky` kontroluje prefixy a výskyt
/// kódu. Ani jedno z toho nedokáže povedať nič o tom, že pod odrezaným
/// prefixom `SQLite: ` zostala klientovi surowá veta s menami tabuľky a
/// stĺpcov. Toto je druhá polovica doktríny: **obsah** obálky nesmie niesť
/// internú schému.
///
/// Negatívna kontrola je v tom istom teste, nie v domnienke: pravidlo sa
/// overí aj na obálke, ktorú karta opravovala, takže ak niekto pokazí
/// predikát, stráž padne na asercii „pravidlo muselo flaknúť známú únikovú
/// vetu“ — nie ticho prejde.
#[test]
fn wi316_straz_schema_nesmie_vojst_do_obálky() {
    use node::modules::finance::error_envelope::{
        schema_shaped, SQLITE_MESSAGE_SHAPES, TABLE_QUALIFIER,
    };

    // 1) negatívna kontrola: známa úniková veta MUSÍ byť flaknutá
    assert!(
        schema_shaped("UNIQUE constraint failed: fin_transaction.book_id, fin_transaction.tx_id"),
        "pravidlo nefunguje — únik z WI 326 by prešiel znova"
    );
    assert!(
        SQLITE_MESSAGE_SHAPES.iter().all(|s| schema_shaped(s)),
        "každá surowá veta SQLite je text tvaru schémy"
    );

    // 2) pin proti falošnej pozitivite: `fin.op:` je label operácie
    //    (fixtúra error_rejected_split_overflow.json), nie meno tabuľky.
    assert!(
        !schema_shaped("fin.op: amount '92233720368547758.08' je mimo rozsah i64 minor units"),
        "label operácie `{TABLE_QUALIFIER}op:` nesmie byť flaknutý — kontrakt je v poriadku"
    );

    // 3) cez celú plochu: žiadna fixtúra neniesie schému
    let mut obálky = Vec::new();
    fixtúry(&kontrakt(), &mut obálky);
    let úniky: Vec<String> = obálky
        .iter()
        .filter(|(_, _, error)| schema_shaped(error))
        .map(|(subor, code, error)| format!("{subor} [{code}] {error}"))
        .collect();
    assert!(
        úniky.is_empty(),
        "WI 326: klientská obálka nesie internú schému v {} obálkach:\n{}",
        úniky.len(),
        úniky.join("\n")
    );
}

/// N3: job `contracts` menuje testy filterom `-- wi316_`. Ak by tento
/// súbor dostal test bez prefixu, filter by ho preskočil a `test result`
/// by ukázal `N filtered out` — stráž by tvrdila, že chráni obálky, a
/// pritom by nebola spustená (D-74: test mimo whitelistu do artifactu
/// neprispieva). Takže si stráž prečíta vlastný zdroj.
#[test]
fn wi316_straz_filter_nesmie_preskocit_žiaden_test() {
    let zdroj = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/node/tests/finance_wi316_error_envelope_guard.rs");
    let text = std::fs::read_to_string(&zdroj)
        .unwrap_or_else(|e| panic!("stráž nevie čítať vlastný zdroj {}: {e}", zdroj.display()));
    let mut testy: Vec<String> = Vec::new();
    let mut riadky = text.lines().map(str::trim).peekable();
    while let Some(riadok) = riadky.next() {
        if riadok != "#[test]" {
            continue;
        }
        let ďalší = *riadky.peek().unwrap_or(&"");
        if let Some(názov) = ďalší.strip_prefix("fn ") {
            testy.push(názov.split('(').next().unwrap_or("").to_string());
        }
    }
    assert!(!testy.is_empty(), "stráž nenašla žiadny test — presúva sa súbor?");
    for name in &testy {
        assert!(
            name.starts_with("wi316_"),
            "test `{name}` nezačína `wi316_` → filter v jobe `contracts` by ho preskočil \
             (D-74: test mimo whitelistu do artifactu neprispieva). Názvy testov v tomto \
             súbore musia začínať prefixom filtru."
        );
    }
    println!("wi316 straz: testov v binarke = {}", testy.len());
}

/// **WI 329:** emisné miesto guardu `import_undo_has_dependents` nesmie do
/// publikovanej vety vložiť **meno tabuľky**.
///
/// Karta 329 vznikla z jednej fixtúry, v ktorej sa objavilo `fin_transaction
/// <id>`. Merané na main je však takýchto miest **18** a tabuliek **10**
/// (`mmex_import.rs`, guard dependencií) a len jedna vetva má fixtúru —
/// zvyšných 17 by sa dalo prepísať nedbalo a CI by to neukázalo.
///
/// Rozšíriť `TABLE_QUALIFIER` na holé meno tabuľky by bol omyl: pravidlo mieri
/// na kvalifikované `fin_*.<stĺpec>` a po rozšírení by flakačne prepisovalo
/// klientské vety, ktoré tabuľku menia vedome. Preto stráž kontroluje
/// **emisiu** (kde sa meno nikdy použiť nemá), nie predikát (kde sa meniť
/// nesmie).
#[test]
fn wi316_straz_emisia_obalky_nesmie_menovat_tabulku() {
    let zdroj = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/node/src/modules/finance/mmex_import.rs");
    let text = std::fs::read_to_string(&zdroj)
        .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", zdroj.display()));

    // (1) meno tabuľky priamo v emitovanom reťazci — `format!("fin_…`
    // Komentáre sa VYNECHÁVAJÚ: stráž číta kód, nie text. (Vlastný dôkaz,
    // prečo: prvá verzia tejto stráže mala rovnaké `format!("fin_` vo vlastnom
    // dokumente a spustila sa sama na seba — WI 331 bol tá istá trieda chyby,
    // len naruby.)
    let priamo: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .filter(|l| l.contains("format!(\"fin_"))
        .map(str::to_string)
        .collect();
    assert!(
        priamo.is_empty(),
        "WI 329: {} emisných miest vkladá meno tabuľky priamo do publikovanej vety:\n{}",
        priamo.len(),
        priamo.join("\n")
    );

    // (2) kľúče mapy klientských názvov
    let mut mapa: Vec<String> = Vec::new();
    let mut v_mape = false;
    for riadok in text.lines() {
        let l = riadok.trim();
        if l.starts_with("const KLIENTSKY_NAZOV") {
            v_mape = true;
            continue;
        }
        if v_mape && l.starts_with("];") {
            v_mape = false;
            continue;
        }
        if v_mape {
            if let Some(z) = l.strip_prefix("(\"") {
                if let Some((k, _)) = z.split_once('"') {
                    mapa.push(k.to_string());
                }
            }
        }
    }
    assert!(
        !mapa.is_empty(),
        "stráž nenašla mapu `KLIENTSKY_NAZOV` — presúva sa alebo sa premenovala?"
    );

    // (3) každá tabuľka, ktorú emisné miesto menuje, musí mať v mape riadok.
    // Fall-back `"záznam"` v klientsky_nazov() je poistka; táto kontrola istí,
    // že naň žiadne emisné miesto nesiahne.
    let mut použité: Vec<String> = Vec::new();
    for riadok in text.lines() {
        let l = riadok.trim();
        if l.starts_with("//") {
            continue;
        }
        if let Some((_, z)) = l.split_once("klientsky_nazov(\"") {
            if let Some((k, _)) = z.split_once('"') {
                použité.push(k.to_string());
            }
        }
    }
    assert!(
        !použité.is_empty(),
        "stráž nenašla žiadne emisné miesto cez `klientsky_nazov(` — emisia sa obíde?"
    );
    let bez_mapy: Vec<&String> = použité.iter().filter(|t| !mapa.contains(t)).collect();
    assert!(
        bez_mapy.is_empty(),
        "WI 329: emisné miesto menuje tabuľku bez klientskeho názvu v mape: {:?}. \
         Pridajte riadok do `KLIENTSKY_NAZOV` — inak klient dostane interné meno \
         tabuľky na drôte.",
        bez_mapy
    );

    println!(
        "wi316 straz: emisií cez mapu = {}, tabuliek v mape = {}",
        použité.len(),
        mapa.len()
    );
}
