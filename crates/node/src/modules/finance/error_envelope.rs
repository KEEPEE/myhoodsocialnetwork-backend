//! **WI 316 (D-127):** JEDNA pomôcka, ktorá z interného textu chyby urobí
//! klientský detail — a JEDNA rodina prefixov, ktorú pozná celý modul.
//!
//! # Prečo tento modul existuje
//! D-127 zakazuje, aby klientská chybová obálka `{ "code": …, "error": … }`
//! niesla interné mapovacie prefixy. Trieda defektu nie je jedna inštancia:
//! `MR 130!199` (import **undo**) a `MR 130!200` (import **commit**)
//! opravili tú istú triedu lokálne, každá vo svojom wrapperi — dve kópie
//! orezávania a dve stráže. Verdikt M2 na karte 311 (#3901): „toto je
//! lokálna oprava, nie odstránenie triedy." Tento modul je to odstránenie:
//! prefixy sú jedna konštanta, orezávanie jedna slučka a stráž jeden test
//! (`tests/finance_wi316_error_envelope_guard.rs`, v CI jobe `contracts`).
//!
//! Kópie, ktoré tento modul nahradil (zmerané na `origin/main`):
//!  * `rest_accounts::reject()` (`:1435`) — orezal len `modul: `,
//!  * wrapper import/**commit** — orezal `modul: `, etapu po kóde,
//!    `book_not_found: ` a `SQLite: `,
//!  * wrapper import/**undo** — orezal `modul: ` a `{code}: `, etapy ani
//!    rodinu `StoreError` nie.
//!
//! # Prečo celá rodina, nie len `SQLite: ` (N1 z verdiktu #3938, zmerané)
//! `StoreError::Display` (`store.rs:673-677`) pripája k textu **celú
//! rodinu** prefixov — `SQLite: `, `I/O: `, `nie je platná obálka: `,
//! `index nesedí s obálkou: ` — a k tomu `modul: ` z `ModuleFailure`
//! (`store.rs:713`). `130!200` orezávalo len `SQLite: `. Fallback
//! `import_failed_rolled_back` nemá žiadnu etapu, takže na klienta vyšlo
//! napr. `I/O: No such file or directory (os error 2) — celá transakcia
//! bola vrátená …`. Helper strihá **celú rodinu**; test na to je test na
//! rodinu, nie na jeden prefix.
//!
//! # Etapy `tvar: ` / `brána: `
//! Pridávajú ich `map_err` v importových wrapperoch (`:1501/:1503`,
//! `:2202/:2204`). Etapu už menuje sám `code` (`import_op_gate_rejected` =
//! brána), takže pre klienta je prefix šum. Strihá sa **len na začiatku**
//! reťazca a **až po detekcii kódu** — `detail.contains("tvar:")` je ihla,
//! ktorou sa kód vôbec zistí. Informatívna veta brány
//! (`split_sum_mismatch: súčet riadkov … nesedí so sumou …`)
//! je jediný prenášač informácie (rozhodnutie ownera vo WI 258) a nesmie
//! byť orezaná ani nikde uprostred.
//!
//! # `{code}: ` head — a prečo ho `reject()` strihať NESMIE (N5, nesúhlas s M2)
//! Menovitý kód sa v `error` objavuje dvoma mechanizmami, ktoré sa nesmú
//! zamieňať:
//!  * **duplicita (≥2×) — defekt:** na importových cestách wrapper skladá
//!    `code` do obálky a veta z vnútornej kontroly už ten istý head niesola
//!    (`book_not_found: modul: book_not_found: kniha neexistuje`). Preto
//!    importové wrappery volajú [`client_detail`] so svojím kódom a head
//!    sa odoberie.
//!  * **transport (1×) — mechanizmus, nie chyba:** `invoices.rs:231-235`
//!    `req_i64(data, "amount_minor", "invoice_amount")` ⇒ `error` =
//!    `invoice_amount: amount_minor musi byt cele cislo`. Kód ≠ kľúč,
//!    výskyt práve **raz**, a `REJECT_CODES` (`rest_accounts.rs:1201-1204`)
//!    podľa tohto prefixu mapuje na `(400, invoice_amount)`. Head tu
//!    **prenáša kód** — odobrať ho znamená rozbiť mapovanie a prepísať 23
//!    zlatých fixtúr. Preto `reject()` volá helper s **prázdny**m kódom:
//!    strihajú sa interné prefixy, head zostáva.
//!
//! Meranie na `origin/main` (fixtúry v `contracts/finance/`, nie odhad):
//! **22** obálok má kód 0×, **23** obálok má kód práve 1× a vždy je to
//! hlavička `{code}: ` (všetky sú hlavy `REJECT_CODES`), **0** obálok má
//! ≥2× a **0** obálok nesie interný prefix. Doktrína, ktorú to diktuje:
//! interný prefix nikde, kód 0× alebo 1× ako hlavička, nikdy ≥2×.

/// Interné prefixy `StoreError::Display` (`store.rs:673-677`), ktoré klient
/// nesmie vidieť (D-127, N1 z verdiktu #3938). `130!200` z tejto rodiny
/// poznal len `SQLite: `.
pub const STORE_ERROR_PREFIXES: &[&str] = &[
    "SQLite: ",
    "I/O: ",
    "nie je platná obálka: ",
    "index nesedí s obálkou: ",
];

/// Prefixy interných etáp: `modul: ` z Display `StoreError::ModuleFailure`
/// (`store.rs:713`) a `brána: ` / `tvar: ` z `map_err` importových
/// wrapperov. Etapu menuje `code`, pre klienta je prefix šum.
pub const STAGE_PREFIXES: &[&str] = &["modul: ", "brána: ", "tvar: "];

/// **WI 326:** surowé vety SQLite. Sú to **texty**, nie prefixy — WI 316
/// odrezal prefix `SQLite: `, ale nieho **telo** zostalo, a telo je to
/// citlivejšie: `UNIQUE constraint failed: fin_transaction.book_id,
/// fin_transaction.tx_id` išlo na klienta. Odstrániť prefix bez tohto
/// pravidla znamenalo odhaliť chorobu a ponechať jej príznak.
pub const SQLITE_MESSAGE_SHAPES: &[&str] = &[
    "UNIQUE constraint failed",
    "PRIMARY KEY must be unique",
    "NOT NULL constraint failed",
    "FOREIGN KEY constraint failed",
    "CHECK constraint failed",
    "no such table",
    "no such column",
];

/// Predpona tabuliek finančného modulu — zmerané, nie odhadnuté:
/// `CREATE TABLE fin_*` je 24 tabuliek (`accounts.rs:92` a ďalšie).
/// Kvalifikované meno `fin_transaction.book_id` je **meno schémy**.
///
/// **WI 328 (oprava klamného opisu):** `fin.op:` prežíva **z mechanického
/// dôvodu**, nie preto, že by pravidlo poznalo „label operácie“. Pravidlo
/// hľadá `.<identifikátor>` a kontroluje identifikátor **pred** bodkou:
/// pri `fin.op:` je ním `fin`, a ten nezačína `fin_`. Keby niekto napísal
/// `fin_op.x`, už by to schému pripomínalo a stráž by to chytilo. Label
/// operácie je teda legálny preto, že sa nekvalifikuje predponou modulu —
/// nie preto, že by bol výslovne povolený.
pub const TABLE_QUALIFIER: &str = "fin_";

/// Poistka, nie optimálny text: ak sem prešiel text tvaru schémy, klient
/// dostane túto vetu a nie meno schémy. Kvalitný text dodáva volajúce miesto,
/// ktoré vie, čo znamenalo zlyhanie (`mmex_import.rs`, WI 326).
pub const SCHEMA_FALLBACK: &str = "interná kontrola databázy zamietla operáciu";

fn je_identifikator(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Prenáša text **internú schému** — meno tabuľky/stĺpca alebo surowú vetu
/// SQLite? Pravidlo je tu jediné (D-37): používá ho helper aj stráž, aby sa
/// nedostali na rozdielne názory.
pub fn schema_shaped(text: &str) -> bool {
    if SQLITE_MESSAGE_SHAPES.iter().any(|s| text.contains(s)) {
        return true;
    }
    // Kvalifikované meno `fin_<tab>.<stlpec>`. Identifikátory sú ASCII,
    // preto indeksovanie po bajtoch nepretrhne UTF-8 hranicu.
    let bajty = text.as_bytes();
    let mut od = 0usize;
    while let Some(n) = text[od..].find('.') {
        let bodka = od + n;
        let mut start = bodka;
        while start > 0 && je_identifikator(bajty[start - 1]) {
            start -= 1;
        }
        let mut end = bodka + 1;
        while end < bajty.len() && je_identifikator(bajty[end]) {
            end += 1;
        }
        // obe strany neprázdne a kvalifikátor je tabuľka modulu
        if start < bodka && end > bodka + 1 && text[start..bodka].starts_with(TABLE_QUALIFIER) {
            return true;
        }
        od = bodka + 1;
    }
    false
}

/// **WI 327 (D-37):** zdieľané klientské vety — jedna veta, jedno meno.
/// Koncovka zákazového hlasu kategórií a projektov (`categories.rs:345/350`,
/// `projects.rs:423/428`); obe kraty ju skladujú do `format!`.
pub const NOVE_PRIRADENIE_ZAKAZANE: &str = "nové priradenie transakcie je zakázané";

/// **WI 327 (D-37):** tá istá veta na dvoch REST dverách — nečíselný
/// `limit` pri plánoch (`rest_plans.rs:100`) aj pri stavaní reportu
/// (`rest_report_builder.rs:281`).
pub const LIMIT_MUSI_BYT_CISLO: &str = "limit musí byť číslo";

/// Klientský detail z interného textu chyby.
///
/// Stríha zľava, kým sa niečo mení (prefixy sa skladajú a navzájom
/// prekrywajú, preto slučka beží do pevného bodu, nie jedno kolo):
///  1. etapy [`STAGE_PREFIXES`] (`modul: `, `brána: `, `tvar: `),
///  2. rodinu [`STORE_ERROR_PREFIXES`] (`SQLite: `, `I/O: `, …),
///  3. head `{code}: ` — **len ak reťazec presne začína prefixom kódu**.
///
/// Prázdny `code` znamená, že volajúci **nemá** vlastný menovitý kód,
/// ktorý by v texte duplikoval: head sa nestríha. To je cesta `rest_accounts::reject()`
/// (volanie s práznym reťazcom), kde `{code}: ` prenáša kód do mapovania
/// `REJECT_CODES` a MUSÍ zostať (N5).
///
/// Vráti detail bez interných prefixov a bez duplicácie kódu; text, ktorý
/// nič z toho neobsahuje, vracia bez zmeny — helper je orezávač, nie
/// prepisovač.
pub fn client_detail(code: &str, raw: &str) -> String {
    let head = format!("{code}: ");
    let mut s = raw;
    loop {
        let pred = s;
        for prefix in STAGE_PREFIXES.iter().chain(STORE_ERROR_PREFIXES.iter()) {
            if let Some(zvyšok) = s.strip_prefix(*prefix) {
                s = zvyšok;
            }
        }
        if !code.is_empty() {
            if let Some(zvyšok) = s.strip_prefix(head.as_str()) {
                s = zvyšok;
            }
        }
        if s == pred {
            let out = s.to_string();
            // **WI 326:** orezať prefix nestačilo — telo SQLite vety nieslo
            // mená stĺpcov. Na ceste **s** menovitým kódom (importové
            // wrappery) je toto jediné miesto, kadiaľ sa interná veta dostáva
            // ku klientovi, takže sa tu zaručí, že text tvaru schémy neprejde.
            //
            // **WI 328 (oprava klamného komentára):** cesta `reject()` sem
            // nedosiahne, lebo volá s prázdnym kódom — ale **nie preto,
            // že by jej text písal náš kód.** `StoreError::Sql(e)` robí
            // `write!(f, "SQLite: {e}")` (`store.rs:673`) a `ModuleFailure`
            // prenesie reťazec domény, v ktorom môže byť surová veta SQLite
            // tiež. Cesta `reject()` je preto chránená samostatne,
            // [`reject_detail`]; tu ostáva len to, že sa nesmie ostriť hlavička
            // kódu, pretože tá je mechanizmus mapovania `REJECT_CODES` (N5).
            return if !code.is_empty() && schema_shaped(&out) {
                SCHEMA_FALLBACK.to_string()
            } else {
                out
            };
        }
    }
}

/// Orezá interné prefixy a **žiadny** head kódu. Volá to
/// `rest_accounts::reject()`: tam `{code}: ` prenáša menovitý kód do
/// mapovania `REJECT_CODES` a MUSÍ zostať (N5). Je to ten istý krok ako
/// [`client_detail`] s práznym kódom — meno existuje, aby sa na
/// volajúcom mieste nedal pomýliť zámer.
pub fn strip_internal_prefixes(raw: &str) -> String {
    client_detail("", raw)
}

/// **WI 328 — druhý koniec D-127.** `reject()` nemá menovitý kód v poli
/// `code`, preto volá [`strip_internal_prefixes`] (= `client_detail` s prázdny
/// reťazec) a schémová poistka v `client_detail` mu neplatí. Diera bola
/// merná: surová veta SQLite (`FOREIGN KEY constraint failed`, `no such
/// table`, alebo budúci index, na ktorého predbežnú kontrolu sa zabudne)
/// prešla ku klientovi ako 422 `rejected` presne s tým textom, lebo
/// `REJECT_CODES` neobsahuje ani jednu UNIQUE/FK hlavičku.
///
/// Pravidlo je jediné a platí pre **obe** cesty: text tvaru schémy sa ku
/// klientovi nedostane nikdy. Na tejto ceste ponechávame hlavičku `{kod}: ` —
/// je mechanizmus mapovania `REJECT_CODES` (N5) — a nahrádzame len telo.
/// Text, ktorý hlavičku nemá, dostane fallback sám o sebe.
pub fn reject_detail(raw: &str) -> String {
    if !schema_shaped(raw) {
        return raw.to_string();
    }
    match raw.split_once(": ") {
        Some((head, _)) if je_hlavicka_kodu(head) => format!("{head}: {SCHEMA_FALLBACK}"),
        _ => SCHEMA_FALLBACK.to_string(),
    }
}

/// Hlavička kódu pre [`reject_detail`]: ASCII `[a-z0-9_]`, dĺžka 1..=40.
/// Zmerané na `REJECT_CODES`: všetky jej vyhovujú; bežná veta bez hlavičky
/// (`fin.op: …`) vyhovujeť nemôže, lebo obsahuje bodku — tá nedostane
/// umelú hlavičku, len fallback.
fn je_hlavicka_kodu(head: &str) -> bool {
    !head.is_empty()
        && head.len() <= 40
        && head
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Kľúče doktríny, ktoré vracia [`envelope_violations`]. Retazce sú
/// stabilné, aby zlyhanie v CI povedalo, ktorú polovicu doktríny zmena
/// porušila — nie len to, že niečo porušené je.
pub const RULE_INTERNAL_PREFIX: &str = "D127_INTERNY_PREFIX";
pub const RULE_CODE_DUPLICATED: &str = "D127_KOD_2X";
pub const RULE_CODE_NOT_HEAD: &str = "D127_KOD_NIE_HLAVICKA";
pub const RULE_IMPORT_CODE_IN_ERROR: &str = "IMPORT_KOD_V_ERROR";
/// **WI 326:** obálka nesmie niesť internú schému (surowá veta SQLite ani
/// kvalifikované meno `fin_*.<stlpec>`). Predchádzajúce pravidlá kontrolovali
/// prefixy a duplicitu kódu — **nie obsah** — a práve preto únik prešiel.
pub const RULE_SCHEMA_LEAK: &str = "D127_SCHEMA_LEAK";

/// Doktrína D-127 ako **jeden predikát** nad ľubovoľnou kódovanou obálkou
/// `{ "code": code, "error": error }` — nie tri kópie asercií v troch
/// súboroch (N2 z verdiktu #3938). Vracia kľúče porušenia; prázdny zoznam
/// znamená, že obálka je v poriadku.
///
/// Pravidlá (presne to, čo diktuje meranie na `origin/main`):
///  * interný prefix (`STAGE_PREFIXES` ∪ `STORE_ERROR_PREFIXES`) nesmie
///    byť v `error` **nikde**, nielen na začiatku —
///    [`RULE_INTERNAL_PREFIX`],
///  * kód sa nesmie v `error` objaviť **dvakrát a viac** — to je duplicita,
///    ktorú spôsobil wrapper, nie mechanizmus — [`RULE_CODE_DUPLICATED`],
///  * ak sa objaví **práve raz**, musí to byť hlavička `{code}: `. Kód
///    voľne uprostred vety nie je transport ani duplicita a stráž ho
///    nepripúšťa, lebo nedokáže rozlíšiť, či ho tam dal wrapper alebo
///    vnútorná kontrola — [`RULE_CODE_NOT_HEAD`],
///  * **WI 326:** text nesmie niesť internú schému — surowú vetu SQLite ani
///    kvalifikované meno [`TABLE_QUALIFIER`].`<stlpec>` — [`RULE_SCHEMA_LEAK`].
///    Toto pravidlo predchádzajúce tri **nedokázali** odhaliť, lebo tie
///    hľadia na prefixy a na kód, nie na obsah správy.
///
/// Dôraz: 1× ako hlavička je **legitímny transport** (N5,
/// `invoices.rs:231-235` → `REJECT_CODES`), nie chyba. Importová rodina je
/// striktnejšia — pozri [`import_envelope_violations`].
pub fn envelope_violations(code: &str, error: &str) -> Vec<&'static str> {
    let mut v = Vec::new();
    for prefix in STAGE_PREFIXES.iter().chain(STORE_ERROR_PREFIXES.iter()) {
        if error.contains(prefix) {
            v.push(RULE_INTERNAL_PREFIX);
            break;
        }
    }
    match error.matches(code).count() {
        0 | 1 => {
            if error.matches(code).count() == 1 && !error.starts_with(&format!("{code}: ")) {
                v.push(RULE_CODE_NOT_HEAD);
            }
        }
        _ => v.push(RULE_CODE_DUPLICATED),
    }
    if schema_shaped(error) {
        v.push(RULE_SCHEMA_LEAK);
    }
    v
}

/// Striktnejšia polovica doktríny pre **importovú rodinu** (`mmex_import`):
/// wrapper menuje kód v poli `code` a import kódy vedome NIE SU v
/// `REJECT_CODES` (D-126, WI 300), takže v `error` nesmie byť ani raz.
/// To je zväzok oboch predchádzajúcich stráží naraz — wi312 tvrdil 0×,
/// wi310 tvrdil „nezačína kódom, ≤1×"; prienik je 0×.
pub fn import_envelope_violations(code: &str, error: &str) -> Vec<&'static str> {
    let mut v = envelope_violations(code, error);
    if error.contains(code) {
        v.push(RULE_IMPORT_CODE_IN_ERROR);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **N1 z verdiktu #3938:** test je na CELÚ rodinu `StoreError`
    /// prefixov, nie len na `SQLite: `. Fallback `import_failed_rolled_back`
    /// nemá etapu, takže každý člen rodiny ním prejde priamo na klienta —
    /// pred opravou to bol napr. `I/O: No such file or directory …`.
    #[test]
    fn client_detail_oreze_celu_rodinu_store_error_prefixov() {
        for prefix in STORE_ERROR_PREFIXES {
            let raw = format!("{prefix}No such file or directory (os error 2)");
            let detail = client_detail("import_failed_rolled_back", &raw);
            assert_eq!(
                detail, "No such file or directory (os error 2)",
                "prefix {prefix:?} nesmie prežiť cez fallback obálku: {raw:?}"
            );
            for p in STORE_ERROR_PREFIXES.iter().chain(STAGE_PREFIXES.iter()) {
                assert!(
                    !detail.contains(p),
                    "v detaili nesmie ostať {p:?} (vstup {raw:?})"
                );
            }
        }
    }

    /// `I/O: ` je ten konkrétny únik, ktorý `130!200` nepokryl — karta ho
    /// menuje menovite, preto je tu samostatne, nie len v slučke vyššie.
    #[test]
    fn client_detail_oreze_io_prefix_a_vetu_s_info_ponechá() {
        let detail = client_detail(
            "import_failed_rolled_back",
            "I/O: No such file or directory (os error 2)",
        );
        assert!(!detail.starts_with("I/O: "), "unikol interný prefix: {detail}");
        assert!(
            detail.contains("No such file or directory"),
            "vetu s informáciou nesmie orezanie vzdať: {detail}"
        );
    }

    /// Prefixy sa skladajú (`sql_err(format!("tvar: {reason}"))` →
    /// Display pripojí `modul: `) a navzájom sa prekrywajú, takže slučka
    /// musí bežať do pevného bodu.
    #[test]
    fn client_detail_oreze_hniezdo_prefixov_do_pevneho_bodu() {
        assert_eq!(
            client_detail("import_op_gate_rejected", "modul: brána: SQLite: x"),
            "x"
        );
        assert_eq!(
            client_detail("import_op_gate_rejected", "SQLite: modul: I/O: x"),
            "x"
        );
    }

    /// Strihá sa LEN na začiatku: `tvar: ` uprostred je súčasť vety a
    /// hlavička brány (`split_sum_mismatch: …`) je jediný prenášač
    /// informácie (WI 258) — nesmie byť orezaná.
    #[test]
    fn client_detail_striha_len_na_zaciatku_a_nezskrtne_hlavicku_brany() {
        assert_eq!(
            client_detail("import_op_shape_rejected", "tvar: op nema kľúč book_id"),
            "op nema kľúč book_id"
        );
        assert_eq!(
            client_detail("import_op_shape_rejected", "tvar: duplicitný tvar: datum"),
            "duplicitný tvar: datum"
        );
        assert_eq!(
            client_detail(
                "import_split_sum_mismatch",
                "modul: brána: split_sum_mismatch: súčet riadkov 4000 nesedí so sumou 5000"
            ),
            "split_sum_mismatch: súčet riadkov 4000 nesedí so sumou 5000"
        );
    }

    /// Head sa odoberie len keď sedí presne `{code}: `. Importové kódy
    /// vedome NIE SU v `REJECT_CODES` (D-126, WI 300), takže ich head v
    /// `error` je duplikát — pole `code` ho nesie strojovo.
    #[test]
    fn client_detail_oreze_head_kodu_len_sedí_presne() {
        assert_eq!(
            client_detail(
                "import_batch_not_found",
                "modul: import_batch_not_found: davka 7 v knihe 3 neexistuje"
            ),
            "davka 7 v knihe 3 neexistuje"
        );
        // Dvojitý head (defekt, ktorý opravili 130!199/130!200) musí
        // skončiť na nultom výskyte.
        assert_eq!(
            client_detail(
                "book_not_found",
                "book_not_found: modul: book_not_found: kniha neexistuje"
            ),
            "kniha neexistuje"
        );
        // Iná hlavička ako kód sa nestrháva: `duplicate_name:` nie je
        // `import_op_gate_rejected:` a nesie informáciu o konflikte.
        assert_eq!(
            client_detail(
                "import_op_gate_rejected",
                "modul: brána: duplicate_name: účet s názvom „Raz“ už v knihe existuje"
            ),
            "duplicate_name: účet s názvom „Raz“ už v knihe existuje"
        );
    }

    /// **N5 z verdiktu #3938 (nesúhlas s M2, zmerané na `invoices.rs:231-235`):**
    /// helper nesmie zahodiť prefix, keď sa kód v reťazci vyskytuje práve
    /// raz — tam prefix **prenáša kód** do mapovania `REJECT_CODES`.
    /// `reject()` preto volá helper s práznym reťazcom a head dostane späť
    /// nedotknutý.
    #[test]
    fn client_detail_s_prazdnym_kodom_nesiahne_na_head_mechanizmus() {
        let raw = "invoice_amount: amount_minor musi byt cele cislo";
        assert_eq!(client_detail("", raw), raw);
        assert_eq!(
            client_detail("", "modul: invoice_tax: dan musi byt nezaporna"),
            "invoice_tax: dan musi byt nezaporna"
        );
        // Prázdny kód nesmie strhnúť ani nic iné: helper bez kóda strihá
        // len internú rodinu.
        //
        // **Tento test pinuje helper, NIE drôt** (poznámka 1 verdiktu #4455,
        // WI 328). Na REST ceste sa surová veta SQLite ku klientovi dostáva
        // jedinou bránou `reject()` (`rest_accounts.rs`), a tá volá
        // `reject_detail` — ktorá schema-shaped telo (`schema_shaped`,
        // `SCHEMA_FALLBACK` v tomto súbore) nahradí vetou bez interných mien
        // (D-127). Tvrdiť, že sa „UNIQUE constraint failed: fin_tx.book_id“
        // dostáva na drôt, znamená čítať tento test bez `reject()`.
        assert_eq!(
            client_detail("", "modul: SQLite: UNIQUE constraint failed: fin_tx.book_id"),
            "UNIQUE constraint failed: fin_tx.book_id"
        );
    }

    /// Text, ktorý neobsahuje interný prefix ani duplicáciu kódu, sa nesmie
    /// meniť — helper nie je prepisovač.
    #[test]
    fn client_detail_nezmení_text_bez_interného_prefixu() {
        let raw = "duplicate_name: účet s názvom „Raz“ už v knihe existuje";
        assert_eq!(client_detail("import_op_gate_rejected", raw), raw);
        assert_eq!(client_detail("", raw), raw);
    }

    /// **N5, zmerané:** 1× ako hlavička je transport a doktrína ho musí
    /// pripustiť; 2× je duplicita a tá musí padnúť. Bez tohto rozlíšenia
    /// by „oprava" rozbila mapovanie `REJECT_CODES`.
    #[test]
    fn envelope_violations_rozlíši_transport_1x_od_duplicitity_2x() {
        let transport = "invoice_amount: amount_minor musi byt cele cislo";
        assert!(envelope_violations("invoice_amount", transport).is_empty());
        let duplicita = "import_batch_not_found: modul: import_batch_not_found: davka neexistuje";
        let v = envelope_violations("import_batch_not_found", duplicita);
        assert!(
            v.contains(&RULE_INTERNAL_PREFIX) && v.contains(&RULE_CODE_DUPLICATED),
            "stará obálka musí padnúť v oboch poloviach: {v:?}"
        );
        // 0× je v poriadku.
        assert!(envelope_violations("book_not_found", "kniha neexistuje").is_empty());
        // interný prefix kdekoľvek, nielen na začiatku
        assert_eq!(
            envelope_violations("x", "detail I/O: error 2"),
            vec![RULE_INTERNAL_PREFIX]
        );
        // kód voľne uprostred vety nie je transport ani duplicita
        assert_eq!(
            envelope_violations("txn_not_found", "pozri txn_not_found v logu"),
            vec![RULE_CODE_NOT_HEAD]
        );
    }

    /// Importová rodina je striktnejšia: kód menuje pole `code`, preto v
    /// `error` nesmie byť ani raz. To je prienik oboch pôvodných stráží.
    #[test]
    fn importová_rodina_vyžaduje_nulový_výskyt() {
        assert_eq!(
            import_envelope_violations("invoice_amount", "invoice_amount: amount_minor"),
            vec![RULE_IMPORT_CODE_IN_ERROR]
        );
        assert!(import_envelope_violations("book_not_found", "kniha neexistuje").is_empty());
    }

    /// **WI 326 — presne tá obálka, ktorá unikla.** Pred týmto pravidlom
    /// vrátila stráž prázdny zoznam: prefix `SQLite: ` bol preč, kód v texte
    /// nebol, a mená stĺpcov nikoho nezaujímali — lebo žiadne pravidlo sa
    /// neptalo na obsah.
    #[test]
    fn schema_pravidlo_chytí_surowú_vetu_sqlite_a_kvalifikované_meno() {
        let uniknutá = "UNIQUE constraint failed: fin_transaction.book_id, fin_transaction.tx_id";
        assert_eq!(
            envelope_violations("import_conflict_with_existing_data", uniknutá),
            vec![RULE_SCHEMA_LEAK],
            "presne táto obálka je na maine, karta ju opravuje"
        );
        // samostatne: surowá veta bez kvalifikovaného mena, aj naopak
        assert!(schema_shaped("no such column: suma"));
        assert!(schema_shaped("fin_tx_split.row_id sedí zle"));
        assert!(!schema_shaped("kniha neexistuje"));
    }

    /// **Pin proti falošnej pozitivite.** `fin.op:` je label operácie, nie
    /// kvalifikované meno tabuľky — zdroj ho stále používa (`finance.rs:853`)
    /// a stráž ho nesmie flaknúť. Bez tohto pinu by pravidlo tlačilo na
    /// zmenu kontraktu, ktorý meniť netreba. **WI 327** prepísal vetu
    /// fixtúry `error_rejected_split_overflow.json` na klientskú slovenčinu
    /// bez labelu — pinujeme obe vety, label aj súčasnú fixtúru.
    #[test]
    fn schema_pravidlo_neflakuje_label_operácie() {
        let ok = "fin.op: amount '92233720368547758.08' je mimo rozsah i64 minor units";
        assert!(
            envelope_violations("rejected", ok).is_empty(),
            "`fin.op:` je label operácie, nie meno tabuľky: {ok}"
        );
        // súčasná veta fixtúry po WI 332 (čiarka + miena) — stráž ju musí
        // nechať prejsť
        let fixtúra =
            "suma '92233720368547758,08 EUR' je príliš veľká — presahuje rozsah, ktorý uzol zvládne uložiť";
        assert!(
            envelope_violations("rejected", fixtúra).is_empty(),
            "súčasná veta fixtúry musí prejsť: {fixtúra}"
        );
        // ani veta končiaca na tabuľku nie je kvalifikované meno
        assert!(!schema_shaped("pozri tabuľku fin_transaction."));
    }

    /// Helper na ceste **s** kódom (import) nesmie pustiť mená schémy ani ako
    /// posledná možnosť. Poistka, nie hlavná oprava — hlavnú dodáva wrapper.
    #[test]
    fn client_detail_s_kódom_nevypustí_mená_schémy() {
        let detail = client_detail(
            "import_conflict_with_existing_data",
            "modul: SQLite: UNIQUE constraint failed: fin_transaction.book_id",
        );
        assert_eq!(detail, SCHEMA_FALLBACK, "helper pustil schému: {detail}");
        assert!(!detail.contains("fin_transaction"), "meno tabuľky ušlo: {detail}");
    }

    /// **WI 328 (druhý koniec D-127):** `reject()` volá helper s prázdym
    /// kódom, takže v `client_detail` schémová poistka neplatí. Musí ju
    /// doručiť [`reject_detail`] — a zároveň ponechať hlavičku `{kod}: `,
    /// o ktorú sa opiera mapovanie `REJECT_CODES` (N5).
    #[test]
    fn reject_detail_nahradi_surovu_schemu_a_ponecha_hlavicku() {
        let d = reject_detail(
            "category_create: UNIQUE constraint failed: fin_category.book_id, fin_category.name",
        );
        assert_eq!(d, format!("category_create: {SCHEMA_FALLBACK}"), "nesprávny detail: {d}");
        assert!(!d.contains("fin_category"), "meno tabuľky ušlo ku klientovi: {d}");
        assert!(
            d.starts_with("category_create: "),
            "hlavička, ktorú mapuje `REJECT_CODES`, musela ostať: {d}"
        );
    }

    /// FK, NOT NULL a `no such table` sú tá istá trieda: `REJECT_CODES`
    /// (počet jej položiek nedrží komentár — prameňom je konštanta sama)
    /// nepozná ani jednu UNIQUE/FK hlavičku, takže bez guardu
    /// by tieto vety skončili ako 422 `rejected` so textom uzla.
    #[test]
    fn reject_detail_drzi_celu_rodinu_sqlite_viet() {
        for raw in [
            "invoice_pay: FOREIGN KEY constraint failed",
            "no such table: fin_reminder_log",
            "txn_create: NOT NULL constraint failed: fin_transaction.amount_minor",
        ] {
            let d = reject_detail(raw);
            assert!(!schema_shaped(&d), "stráž pustila text tvaru schémy: {raw} → {d}");
            assert!(!d.contains("fin_"), "meno schémy ušlo: {raw} → {d}");
        }
    }

    /// Guard nesmie siahať na to, čo schémou nie je — inak by menil
    /// zverejnené obálky (D-69) a porušil N5. `fin.op:` je tu preto, lebo
    /// je to jediná zverejnená veta s bodkou, ktorá by sa dala pomýliť
    /// s kvalifikovaným menom tabuľky.
    #[test]
    fn reject_detail_nesaaha_na_nasi_texty_a_na_label_fin_op() {
        for raw in [
            "invoice_amount: amount_minor musi byt cele cislo",
            "fin.op: amount '92233720368547758.08' je mimo rozsah i64 minor units",
            "category_trashed: kategoria 11111111-1111-4111-8111-111111111111 je v kosu",
        ] {
            assert_eq!(reject_detail(raw), raw, "guard prepísal text, ktorý schémou nie je: {raw}");
        }
    }
}
