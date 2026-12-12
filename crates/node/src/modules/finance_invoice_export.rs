//! **WI 271 (F20.4, D-36):** export **faktúr** do CSV textu — čisté funkcie
//! bez DB, podklad pre účtovníka (karta „export pre účtovníka“).
//!
//! # Čo tento rez **je** a čo **nie**
//!
//! Je to **generátor textu**, nie exportér a nie ruta (rovnaký rez ako
//! WI 225 pre transakcie): žiadne `fin_*`, žiadne čítanie z DB, žiadna REST
//! cesta, žiadny zápis na disk, žiadna migrácia. Volajúci dodá
//! [`ExportInvoice`] (hodnoty, nie ID) a modul poskladá CSV text a povie,
//! koľko riadkov napísal, čo odmietol a pred čím varuje. Napojenie na
//! projekciu je v `finance_book_export.rs` (formát `invoices`) — tá len
//! prekladá riadky, žiadna logika tu neprebúcha.
//!
//! # Jeden riadok na FAKTÚRU, nie na položku
//!
//! Hlavičková úroveň, nie položky. Účtovný podklad je **doklad** (číslo,
//! dátum, protistrana, suma, daň) a presne takto ho účtovník dostáva aj z
//! MMEX; položky (`fin_invoice_item`) vedome vynechané — kniha ich má, ale
//! export ich nepoužíva, lebo viacriadkový doklad by v jednom CSV súbore
//! znamenal opakovanie hlavičky dokladu a sčítanie, ktoré robí účetníkov
//! softvér, nie export. Položky sú otvorená otázka samostatnej karty
//! (podrobný výpis), nie tichá strata údajov: každý doklad je v súbore
//! celý na jednom riadku.
//!
//! # Stĺpce
//!
//! [`HEADERS`]: `Dátum`, `Druh`, `Číslo`, `Protistrana`, `Mena`, `Daň`,
//! `Suma` (WI 271) plus `Uhradené`, `Zostatok` (WI 282, pozri sekciu
//! nižšie). Slovenská hlavička je vzor WI 225; **strojové hodnoty sa
//! neprekladajú** — `Druh` je vždy `Issued`/`Received` ([`KIND_ISSUED`],
//! [`KIND_RECEIVED`]), rovnako ako `Typ` v CSV exporte transakcií. Hlavička
//! je kontrakt: účetný softvér ju číta ako kľúče stĺpcov.
//!
//! * **`Suma` je hrubá suma** (`amount_minor`) — už **vrátane dane**
//!   (M1 nález #3237, invariant v `finance::invoices`: `subtotal +
//!   tax_minor == amount_minor`). Nie je to čiastka po zrážke dane a
//!   nesčítava sa s `Daň`.
//! * **`Daň` je `tax_minor`**; SQL NULL (daň nebola zadaná) je **prázdna
//!   bunka**, nie `0` — nulová daň a nezadaná daň sú dve rôzne pravdy
//!   (D-64: absencia nie je prázdny reťazec, tu sa líšia aspoň v bunke,
//!   ktorú CSV nevie vyjadriť inak).
//! * **Znamienko zostáva v `Suma`** — smer dokladu hovorí `Druh`, nie
//!   znamienko, ale záporná faktúra (dobropis, `qty_x1000` záporné) sa
//!   nesmie pri exporte otočiť.
//! * **`Dátum`** sa píše podľa zdieľaného [`DateFormat`] a jeho platnosť
//!   rozhoduje **tá istá funkcia ako CSV export transakcií**
//!   (`format_date` → spätne `parse_date` z WI 222). Export nikdy
//!   nevytlačí dátum, ktorý by vlastný parser odmietol.
//! * **`Protistrana`** je meno odberateľa/dochádzajúceho. Volajúci ju
//!   dodáva ako text (v rute z `fin_payee`); generátor nepozná ID, preto
//!   sa nevie pomýliť a vypísať UUID.
//!
//! # **WI 282 (F20.5):** `Uhradené` a `Zostatok` — čo sa **skutočne zaplatilo**
//!
//! WI 271 exportoval doklad, ale nie to, či bol zaplatený. Tabuľa nôh
//! `fin_payment_link` je na `main` od migrácie V20 (merge `b3f4c2848`) a
//! karta WI 281 ukázala, že absencia tohto údaju mení uhradenú faktúru
//! na dlh. Účtovník bez `Uhradené`/`Zostatok` nerozlíši otvorenú
//! pohľadávku od vyrovnanej.
//!
//! **Rozhodnutie karty: možnosť A — aditívne rozšírenie formátu
//! `invoices`, nie nový formát.** Odôvodnenie:
//! 1. Medzera je **v samotnom účtovnom podklade**. Nový formát
//!    (`invoices_paid`) by ponechal `invoices` — ten, čo FE a účetník už
//!    používajú — bez odpovede na otázku „zaplatené, alebo dlh?“. Dva
//!    formáty tej istej množiny dokladov by boli dve pravdy, ktoré sa
//!    raz rozídu (D-64).
//! 2. Zmena je **čisto aditívna**: sedem existujúcich stĺpcov si
//!    zachováva meno, poradie aj index; nové stĺpce pribúdajú **na
//!    koniec**. Hlavička sa číta ako kľúče stĺpcov (hlavička modulu) —
//!    kľúčový čitateľ nič nestráca, indexový čitateľ prvých siedmich
//!    stĺpcov tiež nie.
//! 3. Formát `invoices` je mladý (WI 271, `!178`) a **žiadna fixtúra v
//!    `contracts/`** jeho tvar nepinuje (fixtúry sú request/response
//!    JSON, export CSV v `contracts/` nie je). Možnosť B by **tiež**
//!    siahla na pinovanú verejnú konštantu — `SUPPORTED_FORMATS` je
//!    byte-pin vo WI 271 REST teste — teda nie je bez-zmenová.
//!
//! * **`Uhradené`** je súčet magnitúd **živých** nôh faktúry
//!   (`fin_payment_link`, `trashed_on IS NULL` — unlink zasiahne všetky
//!   riadky `link_id`, D-09). Volajúci ho počíta cez
//!   `payment_pairing::sum_paid_minor` (i128 akumulátor, hlasný
//!   `pairing_amount_overflow`); generátor dostáva **hotovú hodnotu**,
//!   schému nepozná. `0` je **fakt** (faktúra nemá živú nohu), nie
//!   absencia údaju — na rozdiel od `Daň`, kde NULL znamená „nebola
//!   zadaná“.
//! * **`Zostatok` = `Suma − Uhradené`** počítaný v **i128** s hlasnou
//!   obranou: `paid_minor` je najviac `i64::MAX` a `amount_minor` môže
//!   byť `i64::MIN`, rozdiel sa preto nemusí zmestiť do i64. Nezmestí-li
//!   sa, riadok padá na [`ERR_REMAINING_OVERFLOW`] — tichý clamp ani
//!   wrap nie je možný (D-35). Brána viaže živé nohy ≤ sumu faktúry,
//!   takže vetva nie je dosiahnuteľná cez API; bráni priamu zápisovú
//!   cestu do projekcie.
//! * **Status do stĺpca nedávame.** `derive_pairing_status` potrebuje
//!   `due_date` a `today` — `due_date` hlavička WI 271 vedome neobsahuje
//!   a `today` by výstup urobil nedeterministickým. Čísla `Uhradené` /
//!   `Zostatok` nesú tú istú pravdu deterministicky: plne uhradená
//!   faktúra má `Zostatok` `0.00`, nezaplatená celý objem. Status
//!   zostáva deriváciou v doméne (reminders), nie uloženým ani
//!   exportovaným tokenom.
//! * Miera meny (D-75) platí pre **všetky tri peňažné stĺpce** riadka —
//!   neznámy kód = surové minor units aj pre `Uhradené`/`Zostatok`.
//!
//! # Miera meny je **per-riadok**, nie per-súbor
//!
//! Textové exporty transakcií (WI 225/229/236/234) majú jednu mierku na
//! súbor, lebo jedna kniha má jednu základnú menu. Faktúry tohto obmedzenia
//! nezdedia: každá nesie vlastný `currency` a faktúra v knihe môže byť v
//! inej mene ako účet. Mierku preto berieme **z registra po kóde riadka**
//! ([`InvoiceExportSettings::currency_scales`]):
//!
//! * kód je v mape → mierka z registra (EUR 2, JPY 0, BTC 8),
//! * kód v mape **nie je** → varovanie [`WARN_CURRENCY_UNKNOWN`] a suma sa
//!   píše **surové minor units** (mierka 0). Mierku **nedomýšľame na 2**
//!   (D-75: nič sa nevynájda); faktúra v `XAU` bez registra je mena, o
//!   ktorej kniha nevie, koľko má desatín — a `2` by bol vynájdený údaj v
//!   účtovnom podklade. (Brána faktúry existenciu v `fin_currency`
//!   nevyžaduje — `invoices::req_currency` kontroluje len tvar `is_currency`,
//!   preto je táto vetva reálne dosiahnuteľná, nie teoretická.)
//!
//! Mierka sa **nvaliduje** tu: register `fin_currency` má `CHECK (scale
//! BETWEEN 0 AND 8)` a `format_amount_i64` je len posun desatinnej čiarky,
//! preto rozsah 0..=4 z WI 225 (mierka *nastavenia súboru*) tu nie je
//! pravidlom — BTC s mierku 8 je v registre legálny a odmietnuť ho by bola
//! nová reč.
//!
//! # Nulová suma je platná hodnota
//!
//! `amount_minor == 0` riadok **neodmietame** (vzor WI 225, D-135) a
//! varujeme pod [`WARN_ZERO_AMOUNT`]. Brána faktúry nulovú sumu odmieta
//! (`invoice_amount: nulova faktura je pusta`), takže taký doklad do
//! projekcie nedostane cesta z API — varovanie je obrana proti údajowi,
//! ktorý v knihe byť môže (oprava projekcie, import), nie pozvánka naň.
//!
//! # Chyby jedného riadka
//!
//! [`ERR_BAD_DATE`] (dátum, ktorý maska nevie vypísať platne),
//! [`ERR_BAD_KIND`] (`kind` mimo uzavretej dvojice `issued`/`received`) a
//! od WI 282 [`ERR_REMAINING_OVERFLOW`] (rozdiel `Suma − Uhradené` mimo
//! i64) —
//! riadok sa nezapíše a export pokračuje; menovité kódy s predponou modulu
//! sú konvencia (QIF má `qif_export_bad_date`, WI 229). Ticho prehodiť
//! neznámy `kind` na `Issued` by znamenalo vymyslieť smer dokladu.
//!
//! # Escaping
//!
//! **Zdieľaný** s CSV exportom transakcií — `push_row` a v nej `write_escaped`
//! z `finance_csv_export` (sú `pub(crate)` práve preto): bunka sa uzatvára do
//! úvodzoviek len ak obsahuje oddeľovač, úvodzovku, novelu alebo vozvratku;
//! vnútorná `"` sa zdvojnásobí; riadok končí `LF`. Druhá implementácia
//! pravidiel RFC 4180 by bola druhá pravda o tom, čo je escapované — a práve
//! `Protistrana` a `Číslo` sú voľný text, kde čiarka aj uvozovka prídu.

use std::collections::BTreeMap;

use crate::modules::finance_amount::format_amount_i64;
use crate::modules::finance_csv::DateFormat;
use crate::modules::finance_csv_export::{cell_text, format_date, push_row, Cell, ExportError};

/// Hlavička exportu — poradie stĺpcov je kontrakt (pozri hlavičku modulu).
/// WI 282 pridáva `Uhradené` a `Zostatok` **na koniec**: prvých sedem
/// stĺpcov si zachováva meno, poradie aj index (aditívna zmena).
pub const HEADERS: [&str; 9] = [
    "Dátum",
    "Druh",
    "Číslo",
    "Protistrana",
    "Mena",
    "Daň",
    "Suma",
    "Uhradené",
    "Zostatok",
];

/// Strojový token `Druh` pre vydanú faktúru. **Neprekladá sa** (vzor `Typ`
/// z WI 225) — export musí byť čitateľný bez ohľadu na jazyk hlavičky.
pub const KIND_ISSUED: &str = "Issued";
/// Strojový token `Druh` pre prijatú faktúru.
pub const KIND_RECEIVED: &str = "Received";

/// Varovanie: mena riadka nie je v registri a jej mierka sa nevie zistiť —
/// suma ide v surových minor units (D-75, žiadne vynájdenie na 2).
pub const WARN_CURRENCY_UNKNOWN: &str = "invoice_export_currency_unknown";
/// Varovanie: doklad s nulovou sumou (platná hodnota, D-135).
pub const WARN_ZERO_AMOUNT: &str = "invoice_export_zero_amount";

/// Chyba riadka: dátum, ktorý maska nevie vypísať platne.
pub const ERR_BAD_DATE: &str = "invoice_export_bad_date";
/// Chyba riadka: `kind` mimo uzavretej dvojice `issued`/`received`.
pub const ERR_BAD_KIND: &str = "invoice_export_bad_kind";
/// Chyba riadka (WI 282): `Zostatok` (`Suma − Uhradené`, počítaný v i128)
/// sa nezmestí do i64. Cez bránu nedosiahnuteľná (nohy viazané ≤ suma
/// faktúry); obrana proti priamemu zápisu do projekcie. Tichý clamp ani
/// wrap nie je možný — riadok sa nezapíše a export pomenuje dôvod (D-35).
pub const ERR_REMAINING_OVERFLOW: &str = "invoice_export_remaining_overflow";

/// Jeden doklad. Všetky hodnoty, nie ID — generátor nepozná schému.
///
/// `Default` je užitočný pre testy (doklad bez protistrany a bez dane je
/// platný tvar, nie chyba).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportInvoice {
    /// Stopa pôvodu v knihe (1..=n v poradí čítania). Nie je to stĺpec
    /// súboru — je to identifikátor, ktorý spája chybu a varovanie s
    /// dokladom (rovnaká úloha ako `source_id` vo WI 225).
    pub source_id: i64,
    pub year: i64,
    pub month: u32,
    pub day: u32,
    /// Abeceda perzistencie: `issued` | `received`. Generátor z nej robí
    /// strojový token `Druh`; iná hodnota je [`ERR_BAD_KIND`].
    pub kind: String,
    /// Číslo dokladu (`fin_invoice.number`) — voľný text, escaping povinný.
    pub number: String,
    /// Meno protistrany (odberateľ pri `issued`, dochádzajúci pri
    /// `received`). Prázdne = doklad bez protistrany, čo je platný stav
    /// (`counterparty_id` je NULL).
    pub counterparty: String,
    /// Mena dokladu, 3 veľké písmená.
    pub currency: String,
    /// `tax_minor`; `None` = SQL NULL → **prázdna** bunka `Daň`.
    pub tax_minor: Option<i64>,
    /// **Hrubá** suma vrátane dane (`amount_minor`, M1 #3237). Znamienko sa
    /// zachováva (dobropis).
    pub amount_minor: i64,
    /// **WI 282:** skutočne uhradené — súčet magnitúd živých nôh
    /// (`fin_payment_link`, `trashed_on IS NULL`), ktorý volajúci počítal
    /// cez `payment_pairing::sum_paid_minor` (i128 akumulátor, hlasný
    /// prekročenie). `0` je **fakt** (žiadna živá noha), nie absencia
    /// údaju — na rozdiel od `tax_minor`, kde `None` znamená „nebola
    /// zadaná“.
    pub paid_minor: i64,
}

/// Nastavenie generátora.
#[derive(Debug, Clone)]
pub struct InvoiceExportSettings {
    /// Oddeľovač bunky; uzavretá množina CSV rezu (`,` `;` `|` TAB).
    pub delimiter: char,
    /// Desatinný oddelovač textu sumy.
    pub decimal_sep: char,
    /// Maska dátumu (zdieľaná s importom, WI 222).
    pub date_format: DateFormat,
    /// Miera meny **podľa kódu**: kód → `scale` z registra `fin_currency`.
    /// Kód mimo mapy je neznáma mena → varovanie a surové minor units.
    /// `BTreeMap`, nie `HashMap`, aby poradie lookupu nebolo závislé od
    /// hashovania (rovnaký dôvod ako indexy v `finance_book_export`).
    pub currency_scales: BTreeMap<String, usize>,
}

impl Default for InvoiceExportSettings {
    fn default() -> Self {
        Self {
            delimiter: ',',
            decimal_sep: '.',
            date_format: DateFormat::Ymd,
            currency_scales: BTreeMap::new(),
        }
    }
}

impl InvoiceExportSettings {
    /// Validácia nastavení. Miera meny tu nie je kontrola — tá je údaj
    /// registra (CHECK 0..=8), nie nastavenie súboru; pozri hlavičku
    /// modulu. Uzavretá množina oddeľovača je zdieľaná s CSV rezom.
    pub fn validate(&self) -> Result<(), ExportError> {
        if !crate::modules::finance_csv::CSV_DELIMITERS.contains(&self.delimiter) {
            return Err(ExportError::BadDelimiter {
                value: self.delimiter,
            });
        }
        Ok(())
    }
}

/// Chyba jedného dokladu (stopa pôvodu + menovitý kód). Doklad sa
/// nezapíše, export pokračuje ďalej.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceExportRowError {
    pub source_id: i64,
    pub code: &'static str,
    pub detail: String,
}

/// Výsledok: CSV text a počty, bez zápisu nikam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceExportReport {
    pub csv: String,
    pub rows_written: usize,
    pub errors: Vec<InvoiceExportRowError>,
    pub warnings: Vec<String>,
}

/// `issued`/`received` → strojový token `Druh`. Uzavretá dvojica (D-36
/// abeceda perzistencie); `None` = hodnota, ktorú generátor nepozná a
/// nesmie si ju domyslieť.
pub fn kind_token(kind: &str) -> Option<&'static str> {
    match kind {
        "issued" => Some(KIND_ISSUED),
        "received" => Some(KIND_RECEIVED),
        _ => None,
    }
}

/// List faktúr **pripravený na vykreslenie** (WI 352): 9 stĺpcov podľa
/// `HEADERS` ako `Cell`. Volá ho `export_invoices` (WI 271/282) aj
/// generátor XLSX (WI 352) — poradie stĺpcov, znenie buniek, mierka riadka
/// aj varovania majú jedno miesto (D-37).
pub(crate) struct InvoiceSheet {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<Vec<Cell>>,
    pub(crate) errors: Vec<InvoiceExportRowError>,
    pub(crate) warnings: Vec<String>,
}

/// Pripraviť list faktúr. **Nevaliduje** `settings` — to robí vstupný bod
/// generátora, aby bola menovitá chyba rovnaká pre každý formát.
pub(crate) fn invoice_sheet(
    invoices: &[ExportInvoice],
    settings: &InvoiceExportSettings,
) -> InvoiceSheet {
    let mut ordered: Vec<&ExportInvoice> = invoices.iter().collect();
    ordered.sort_by(|a, b| {
        (a.year, a.month, a.day, a.source_id).cmp(&(b.year, b.month, b.day, b.source_id))
    });

    // Hlavička je konštanta `HEADERS` — čítajú ju CSV aj XLSX, nikto ju
    // neprepisuje (D-37; WI 282 ju rozšíril aditívne na koniec).
    let headers: Vec<String> = HEADERS.iter().map(|h| h.to_string()).collect();
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut errors: Vec<InvoiceExportRowError> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for inv in ordered {
        let Some(date_text) = format_date(inv.year, inv.month, inv.day, settings.date_format)
        else {
            errors.push(InvoiceExportRowError {
                source_id: inv.source_id,
                code: ERR_BAD_DATE,
                detail: format!(
                    "dátum {}/{}/{} sa nedá vypísať maskou {:?} a spätne prečítať",
                    inv.year, inv.month, inv.day, settings.date_format
                ),
            });
            continue;
        };
        let Some(typ) = kind_token(&inv.kind) else {
            errors.push(InvoiceExportRowError {
                source_id: inv.source_id,
                code: ERR_BAD_KIND,
                detail: format!("kind '{}' nie je issued ani received", inv.kind),
            });
            continue;
        };

        // Miera meny riadku z registra. Neznámy kód = surové minor units
        // (mierka 0) a hlasné varovanie — mierka sa nedomýšľa na 2 (D-75).
        let scale = match settings.currency_scales.get(&inv.currency) {
            Some(s) => *s,
            None => {
                warnings.push(format!(
                    "{WARN_CURRENCY_UNKNOWN}: mena '{}' (doklad source_id={}, číslo '{}') nie je \
                     v registri fin_currency — sumy (Suma, Uhradené, Zostatok) sa píšu v surových \
                     minor units, mierka sa nedomýšľala (D-75)",
                    inv.currency, inv.source_id, inv.number
                ));
                0
            }
        };

        if inv.amount_minor == 0 {
            warnings.push(format!(
                "{WARN_ZERO_AMOUNT}: doklad source_id={} (číslo '{}', {}) má nulovú sumu — \
                 exportujeme ho, nulová suma je platná hodnota (D-135)",
                inv.source_id, inv.number, typ
            ));
        }

        // **WI 282:** `Zostatok = Suma − Uhradené` v **i128** s hlasnou
        // obranou. `paid_minor` ≤ `i64::MAX` (z `sum_paid_minor`) a
        // `amount_minor` môže byť `i64::MIN`, preto rozdiel nie je i64
        // aritmetika: nezmestí-li sa, riadok padá na menovitý kód —
        // tichý clamp ani wrap by bol klam v účtovnom podklade (D-35).
        let remaining = inv.amount_minor as i128 - inv.paid_minor as i128;
        let Ok(remaining_minor) = i64::try_from(remaining) else {
            errors.push(InvoiceExportRowError {
                source_id: inv.source_id,
                code: ERR_REMAINING_OVERFLOW,
                detail: format!(
                    "zostatok {remaining} (suma {} − uhradené {}) sa nezmestí do i64 — riadok sa \
                     nezapíše, aritmetika sa mlčky neusekne (D-35)",
                    inv.amount_minor, inv.paid_minor
                ),
            });
            continue;
        };

        let cells: Vec<Cell> = vec![
            Cell::Date {
                year: inv.year,
                month: inv.month,
                day: inv.day,
                text: date_text,
            },
            Cell::Text(typ.to_string()),
            Cell::Text(inv.number.clone()),
            Cell::Text(inv.counterparty.clone()),
            Cell::Text(inv.currency.clone()),
            // `Daň`: None = SQL NULL → **prázdna** bunka. Nie `0` — nezadaná
            // daň nie je nulová daň.
            match inv.tax_minor {
                Some(tax) => Cell::Amount {
                    minor: tax,
                    scale,
                    text: format_amount_i64(tax, settings.decimal_sep, scale),
                },
                None => Cell::Text(String::new()),
            },
            Cell::Amount {
                minor: inv.amount_minor,
                scale,
                text: format_amount_i64(inv.amount_minor, settings.decimal_sep, scale),
            },
            // WI 282: miera riadka platí pre všetky tri peňažné stĺpce
            // (D-75) — neznámy kód = surové minor units všade.
            Cell::Amount {
                minor: inv.paid_minor,
                scale,
                text: format_amount_i64(inv.paid_minor, settings.decimal_sep, scale),
            },
            Cell::Amount {
                minor: remaining_minor,
                scale,
                text: format_amount_i64(remaining_minor, settings.decimal_sep, scale),
            },
        ];
        rows.push(cells);
    }

    InvoiceSheet {
        headers,
        rows,
        errors,
        warnings,
    }
}

/// Zoznam dokladov na CSV text.
///
/// Riadky sa **zoradia** podľa `(rok, mesiac, deň, source_id)` —
/// deterministický výstup bez ohľadu na poradie vstupu (rovnaké
/// rozhodnutie ako WI 225). Vstup rute je už zoradený SQL (`date,
/// invoice_id`), zoradenie tu je poistka, že generátor nevydáva poradie
/// podľa toho, ako mu kto podal vector.
///
/// Prázdny vstup je platný vstup: výstupom je **len hlavička** (WI 216 —
/// exportér neodmieta prázdnu knihu).
///
/// **WI 352:** renderer nad `invoice_sheet` — ten istý pripravený list
/// číta generátor XLSX, takže `HEADERS` a znenie buniek existujú raz.
pub fn export_invoices(
    invoices: &[ExportInvoice],
    settings: &InvoiceExportSettings,
) -> Result<InvoiceExportReport, ExportError> {
    settings.validate()?;

    let sheet = invoice_sheet(invoices, settings);
    let mut csv = String::new();
    push_row(&mut csv, &sheet.headers, settings.delimiter);
    let mut line: Vec<&str> = Vec::with_capacity(sheet.headers.len());
    for row in &sheet.rows {
        line.clear();
        line.extend(row.iter().map(cell_text));
        push_row(&mut csv, &line, settings.delimiter);
    }

    Ok(InvoiceExportReport {
        csv,
        rows_written: sheet.rows.len(),
        errors: sheet.errors,
        warnings: sheet.warnings,
    })
}
