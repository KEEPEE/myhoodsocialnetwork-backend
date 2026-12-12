//! **WI 340 (F20.6, D-179):** PDF faktúry — jeden slovenský A4 template
//! (`GET …/invoices/{id}/pdf`). **D-09/D-35:** čisté generovanie (žiadny
//! zápis, žiadny `now()`; peniaze z **i64 minor units** cez
//! `format_amount_client`, nikdy `f64`). **D-37:** uhradené počíta volajúci
//! tou istou funkciou ako export WI 282. **D-75:** mierku prináša volajúci.
//! **D-127/D-64:** menovité kódy, žiadny žargón navonok. Diakritiku WinAnsi
//! nepozná — PDF potrebuje **vložený TTF** (Type0/Identity-H + `ToUnicode`),
//! inak extraktor vráti surové GID (chyba printpdf/genpdf). Font je asset
//! repozitára `assets/fonts/Roboto-Regular.ttf` (Roboto, **Apache-2.0**,
//! licencia vedľa); W pole aj `ToUnicode` sa počítajú z toho istého súboru.

use crate::modules::finance_amount::format_amount_client;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, StringFormat};
use owned_ttf_parser::{AsFaceRef, OwnedFace};
use std::collections::BTreeMap;

/// Asset repozitára (515 KB, Apache-2.0, LICENSE vedľa) — nie systémová písmo.
const FONT_BYTES: &[u8] = include_bytes!("../../assets/fonts/Roboto-Regular.ttf");

/// A4 v bodoch (595 × 842) — karta: jeden A4 template.
const PAGE_W: i64 = 595;
const PAGE_H: i64 = 842;
const MARGIN: i64 = 50;

/// Menovité kódy (D-127): `font` = hlasná obrana proti poškodenému assetu
/// (chyba buildu, nie dát); `overflow` = aritmetická obrana ako export
/// (`invoice_export_remaining_overflow`), cez bránu nedosiahnuteľná (noha
/// viazaná ≤ suma); `failed` = vnútorná chyba, text knižnice navonok nikdy.
pub const ERR_FONT: &str = "invoice_pdf_font";
pub const ERR_OVERFLOW: &str = "invoice_pdf_overflow";
pub const ERR_FAILED: &str = "invoice_pdf_failed";

#[derive(Debug)]
pub struct PdfError {
    pub code: &'static str,
    /// Interná príčina — len do logu, nie do odpovede (D-127).
    pub message: String,
}

fn pdf_err(code: &'static str, message: impl Into<String>) -> PdfError {
    PdfError { code, message: message.into() }
}

/// Template je **dáta**: zoznam riadkov `(text, size, x)` (karta pripúšťa).
/// `pub` od WI 567 — zdieľa ho generický renderer [`render_pdf_lines`]
/// (report zhody importu tlačí tú istú mechaniku PDF, nie druhú kópiu).
pub type PdfLine = (String, i64, i64);

/// **WI 372 (časť b, #5771 C):** snímka daňových údajov jednej strany tak,
/// ako vyzerala v čase vystavenia. Volajúci ju plní zo snímkových stĺpcov
/// `fin_invoice` (`book_*` / `counterparty_*`, V26 z časti (a)) a podľa
/// `kind` rozhoduje, ktorá strana je dodávateľ a ktorá odberateľ — template
/// nerozhoduje (#5771 C). `None` = údaj pri vystavení nebol; netlačí sa
/// **celý riadok**, hodnotu ani popisk (**#5800**, ktoré mení #4328 (2)),
/// a hodnota sa nikdy nedopĺňa údajom druhej strany (#5771).
#[derive(Default)]
pub struct TaxSnapshot {
    pub ico: Option<String>,
    pub dic: Option<String>,
    pub ic_dph: Option<String>,
    pub iban: Option<String>,
}

/// Vstupy — všetko prečítané a prepočítané volajúcim; modul nedotazuje a
/// nezapisuje (D-09). `paid/remaining_minor` prináša handler z cesty WI 282.
pub struct InvoicePdfInput {
    pub book_name: String,
    pub payee_name: String,
    pub number: String,
    pub date_text: String,
    pub due_date_text: Option<String>,
    /// **WI 372 (b):** daňová snímka strany pod DODÁVATEĽ. Mená strán
    /// (`book_name`/`payee_name`) už volajúci vymenil podľa `kind`
    /// (`rest_invoices.rs`) — tá istá výmena platí aj pre tieto snímky.
    pub supplier_tax: TaxSnapshot,
    /// **WI 372 (b):** daňová snímka strany pod ODBERATEĽ.
    pub customer_tax: TaxSnapshot,
    /// **WI 372 (b):** dátum dodania formátovaný maskou knihy; `None` =
    /// faktúra ho nemá — riadok sa netlačí vôbec (**#5800**, mení #4328 (2)).
    pub delivery_date_text: Option<String>,
    pub currency: String,
    pub scale: usize,
    pub amount_minor: i64,
    pub tax_minor: Option<i64>,
    pub paid_minor: i64,
    pub remaining_minor: i64,
    /// `(seq, popis, qty_x1000, unit_price_minor)` — poradie podľa `seq`.
    pub items: Vec<(i64, String, i64, i64)>,
    pub note: Option<String>,
    /// **WI 375 (rozhodnutie riaditeľa na #4416, variant C):** ak je faktúra v
    /// koši, doklad sa **neprestáva vracať** (200, parita s detailom — D-37),
    /// ale musí to byť na ňom vidieť. `Some(dátum)` = `trashed_on` faktúry.
    /// Karta: marker na **každej** strane + riadok v hlavičke s dátumom.
    pub trashed_on: Option<String>,
}

/// Štyri daňové sloty jednej strany: `(popisk, hodnota zo snímky)` v
/// poradí, v akom sa tlačia na doklad. `None` = údaj chýbal v čase
/// vystavenia; volajúci vtedy vynechá **celý riadok**, teda aj popisk
/// (**#5800**, ktoré mení #4328 (2)).
fn tax_slots(tax: &TaxSnapshot) -> [(&'static str, Option<&str>); 4] {
    [
        ("IČO:", tax.ico.as_deref()),
        ("DIČ:", tax.dic.as_deref()),
        ("IČ DPH:", tax.ic_dph.as_deref()),
        ("IBAN:", tax.iban.as_deref()),
    ]
}

/// Text markera. Menovitý, nie generovaný — aby test dal zmysel aj o rok.
const MARKER_TEXT: &str = "ZMAZANÁ FAKTÚRA";
/// Veľkosť a sklon markera (karta: „šikmý text cez stranu“).
const MARKER_SIZE: i64 = 46;
/// cos 30° a sin 30° v **šestnástkových** bodoch, nie v `f64` aritmetike
/// sumy (D-35 sa týka peňazí; tu ide o geometriu stránky, nie o čiastku).
const MARKER_COS: f32 = 0.866_025_4;
const MARKER_SIN: f32 = 0.5;

/// Vyrenderuje PDF. **Čisté** (D-09): žiadny zápis, žiadny clock.
pub fn render_invoice_pdf(input: &InvoicePdfInput) -> Result<Vec<u8>, PdfError> {
    let owned = OwnedFace::from_vec(FONT_BYTES.to_vec(), 0)
        .map_err(|e| pdf_err(ERR_FONT, format!("font asset sa nepodarilo prečítať: {e}")))?;
    let face = owned.as_face_ref();
    let adv = |gid: u16| -> u16 { face.glyph_hor_advance(owned_ttf_parser::GlyphId(gid)).unwrap_or(0) };
    let gid = |c: char| -> u16 { face.glyph_index(c).map(|g| g.0).unwrap_or(0) };
    let money = |v: i64| format_amount_client(v, input.scale, Some(&input.currency));

    // --- riadky templateu (D-179) ------------------------------------------
    let mut lines: Vec<PdfLine> = Vec::new();
    let mut add = |text: String, size: i64, x: i64| lines.push((text, size, x));
    add("FAKTÚRA".into(), 22, MARGIN);
    // **WI 375:** doklad v koši sa vráti (200, parita s detailom), ale na
    // papieri o tom musí byť reč. Riadok je pod nadpisom, nie v päte —
    // list sa skladá a pata zmizne. Dátum berieme z `trashed_on`, teda z
    // tej istej hodnoty, ktorou kniha koš označila (D-37, žiadne `now()`).
    if let Some(day) = &input.trashed_on {
        add(format!("DOKLAD ZMAZANÝ {day}"), 12, MARGIN);
    }
    add(format!("Číslo: {}", input.number), 12, MARGIN);
    add(String::new(), 12, MARGIN);
    add("DODÁVATEĽ".into(), 12, MARGIN);
    add(input.book_name.clone(), 11, MARGIN + 12);
    // IČO/DIČ/IČ DPH/IBAN: D-179 menuje tieto náležitosti dokladu. WI 372
    // (časť a) pridal úložisko: vlastné údaje knihy sú kľúče `book.*` v
    // `fin_setting`, údaje protistrany stĺpce `fin_payee`; každá faktúra si
    // v čase vystavenia odloží **snímku** oboch strán (osem stĺpcov
    // `book_*`/`counterparty_*`, V26). Doklad tlačí túto snímku, nie živé
    // hodnoty — neskoršia zmena adresára nesmie prepísať už vystavený
    // doklad (#5772).
    // Rozhodnutie riaditeľa **#5771 (C)**: PDF vyplní oba bloky — pod
    // DODÁVATEĽ údaje dodávateľa, pod ODBERATEĽ údaje odberateľa; ktorá
    // strana je kto, rozhoduje volajúci podľa `kind` (`rest_invoices.rs`).
    // Prázdny údaj sa netlačí s hodnotou a nikdy sa nedopĺňa údajom
    // druhej strany. Rozhodnutie riaditeľa **#5800** mení #4328 (2): veta
    // „prázdny údaj sa netlačí“ znamená **celý riadok** — pri prázdnnej
    // snímke sa pod DODÁVATEĽ neobjaví ani popisk. Doklad dostane cudzí
    // človek a päť holých `IČO:` / `DIČ:` / `IČ DPH:` / `IBAN:` vyzerá ako
    // chyba v doklade. Obe strany sa tlačia tým istým pravidlom; merané na
    // binárke `wi372_pdf_tax_blocks`.
    for (slot, value) in tax_slots(&input.supplier_tax) {
        if let Some(v) = value {
            add(format!("{slot} {v}"), 11, MARGIN + 12);
        }
    }
    add(String::new(), 12, MARGIN);
    add("ODBERATEĽ".into(), 12, MARGIN);
    add(input.payee_name.clone(), 11, MARGIN + 12);
    // Daňové údaje odberateľa zo snímky (#5771 C). Prázdny údaj sa netlačí
    // vôbec — ani riadok, ani popisk — a od **#5800** to platí pre obe
    // strany, teda aj pre blok DODÁVATEĽ vyššie (merané na binárke
    // `wi372_pdf_tax_blocks`).
    for (slot, value) in tax_slots(&input.customer_tax) {
        if let Some(v) = value {
            add(format!("{slot} {v}"), 11, MARGIN + 12);
        }
    }
    add(String::new(), 12, MARGIN);
    add(format!("Dátum vystavenia: {}", input.date_text), 11, MARGIN);
    // WI 372 (časť b): dátum dodania tlačí hodnotu, ak ju faktúra má
    // (`delivery_date`, V26). Pri NULL sa riadok netlačí vôbec (**#5800**,
    // mení #4328 (2)): holý popisk `Dátum dodania:` bol doslovným výkladom
    // vety „prázdny údaj sa netlačí“.
    if let Some(d) = &input.delivery_date_text {
        add(format!("Dátum dodania: {d}"), 11, MARGIN);
    }
    if let Some(due) = &input.due_date_text { add(format!("Dátum splatnosti: {due}"), 11, MARGIN); }
    add(String::new(), 12, MARGIN);
    add("POLOŽKY".into(), 12, MARGIN);
    for (seq, desc, qty, price) in &input.items {
        let (qty_t, price_t) = (format_amount_client(*qty, 3, None), format_amount_client(*price, input.scale, None));
        let wrapped = wrap_width(&format!("{seq}. {desc}"), PAGE_W - 2 * MARGIN - 260, 11, &gid, &adv);
        for (i, chunk) in wrapped.into_iter().enumerate() {
            add(if i == 0 { format!("{chunk}    Množstvo: {qty_t}   Cena/j.: {price_t}") } else { chunk }, 11, MARGIN);
        }
    }
    add(String::new(), 12, MARGIN);
    // `amount_minor` = suma **vrátane dane** (WI 262); DPH len keď daň je.
    let tx = PAGE_W - 2 * MARGIN - 240;
    if let Some(tax) = input.tax_minor {
        let net = i64::try_from(input.amount_minor as i128 - tax as i128)
            .map_err(|_| pdf_err(ERR_OVERFLOW, "suma bez DPH sa nezmestí do rozsahu dokladu"))?;
        add(format!("Suma bez DPH: {}", money(net)), 11, tx);
        add(format!("DPH: {}", money(tax)), 11, tx);
    }
    add(format!("Spolu: {}", money(input.amount_minor)), 13, tx);
    add(format!("Uhradené: {}", money(input.paid_minor)), 11, tx);
    add(format!("Zostatok: {}", money(input.remaining_minor)), 13, tx);
    if let Some(note) = &input.note {
        add(String::new(), 12, MARGIN);
        for chunk in wrap_width(note, PAGE_W - 2 * MARGIN, 10, &gid, &adv) { add(chunk, 10, MARGIN); }
    }

    // Mechanika stránky (GID mapy, marker, PDF objekty) je od WI 567
    // verejná [`render_pdf_lines`] — report zhody importu tlačí tú istú
    // mechaniku so svojimi riadkami, nie druhú kópiu. Faktúra tu len
    // zložila `lines` a volá renderer; výstup je bajt od bajtu ten istý.
    render_pdf_lines(&lines, if input.trashed_on.is_some() { Some(MARKER_TEXT) } else { None })
}

/// **Generický renderer textových strán PDF** (WI 567 — extrakcia z
/// `render_invoice_pdf`, aby report zhody importu nemal druhú kópiu
/// mechaniky: vložkový TTF asset, Identity-H GID mapy, `ToUnicode` CMap,
/// A4 595×842). **Čistý** (D-09): žiadny zápis, žiadny clock. `lines` sú
/// `(text, veľkosť, x)` a tlačia sa v poradí v akom ležia (list sa skladá
/// odhora, pretečenie ide na novú stránku). `marker_text` je voliteľný
/// šikmý šedý nápis cez strany (WI 375) — faktúra ho platí pri doklade v
/// koši, report zhody importu nie.
pub fn render_pdf_lines(lines: &[PdfLine], marker_text: Option<&str>) -> Result<Vec<u8>, PdfError> {
    let owned = OwnedFace::from_vec(FONT_BYTES.to_vec(), 0)
        .map_err(|e| pdf_err(ERR_FONT, format!("font asset sa nepodarilo prečítať: {e}")))?;
    let face = owned.as_face_ref();
    let upem = face.units_per_em();
    if upem == 0 { return Err(pdf_err(ERR_FONT, "font asset nie je škálovateľný")); }
    let adv = |gid: u16| -> u16 { face.glyph_hor_advance(owned_ttf_parser::GlyphId(gid)).unwrap_or(0) };
    let gid = |c: char| -> u16 { face.glyph_index(c).map(|g| g.0).unwrap_or(0) };

    // --- GID (Identity-H: CID == GID) a stránky -----------------------------
    let mut used: BTreeMap<u16, u32> = BTreeMap::new();
    for line in lines {
        for c in line.0.chars() { used.entry(gid(c)).or_insert(c as u32); }
    }
    if let Some(mt) = marker_text {
        // Marker musí mať svoje GID v `W` aj v `ToUnicode`, inak z neho
        // extraktor dostane surové GID (presná chyba, ktorú WI 340 liečila).
        for c in mt.chars() { used.entry(gid(c)).or_insert(c as u32); }
    }
    let mut pages: Vec<Vec<Operation>> = Vec::new();
    let mut ops: Vec<Operation> = Vec::new();
    let mut y = PAGE_H - MARGIN;
    for (text, size, x) in lines {
        let step = size + 6;
        if y - step < MARGIN {
            pages.push(std::mem::take(&mut ops));
            y = PAGE_H - MARGIN;
        }
        y -= step;
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Integer(*size)]));
        ops.push(Operation::new("Tm", vec![Object::Integer(1), Object::Integer(0), Object::Integer(0), Object::Integer(1), Object::Integer(*x), Object::Integer(y)]));
        let bytes: Vec<u8> = text.chars().flat_map(|c| gid(c).to_be_bytes()).collect();
        ops.push(Operation::new("Tj", vec![Object::String(bytes, StringFormat::Hexadecimal)]));
        ops.push(Operation::new("ET", vec![]));
    }
    pages.push(ops);

    // **WI 375: marker na každej strane.** Operácie idú **pred** text strany,
    // čiže sa kreslia pod ním — šikmý šedý nápis nesmie sťažiť čítanie
    // sumy. Sklon je matica `Tm` (rotácia), nie nakreslená čiara: text
    // zostáva textom a extraktor ho nájde (test na to spolíha).
    let marker_ops: Vec<Operation> = if let Some(mt) = marker_text {
        let w_pts: i64 = mt
            .chars()
            .map(|c| adv(gid(c)) as i64 * MARKER_SIZE / 1000)
            .sum();
        let half = w_pts as f32 / 2.0;
        let x = (PAGE_W as f32 / 2.0 - half * MARKER_COS) as i64;
        let y = (PAGE_H as f32 / 2.0 - half * MARKER_SIN) as i64;
        let bytes: Vec<u8> = mt.chars().flat_map(|c| gid(c).to_be_bytes()).collect();
        vec![
            Operation::new("rg", vec![Object::Real(0.78), Object::Real(0.78), Object::Real(0.78)]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Integer(MARKER_SIZE)]),
            Operation::new(
                "Tm",
                vec![
                    Object::Real(MARKER_COS),
                    Object::Real(MARKER_SIN),
                    Object::Real(-MARKER_SIN),
                    Object::Real(MARKER_COS),
                    Object::Integer(x),
                    Object::Integer(y),
                ],
            ),
            Operation::new("Tj", vec![Object::String(bytes, StringFormat::Hexadecimal)]),
            Operation::new("ET", vec![]),
            // farba sa vracia na čiernu: stránky síce majú vlastný stream,
            // ale jeden grafický stav sa prenáša a ďalší obsah nesmie zdediť šedú
            Operation::new("rg", vec![Object::Real(0.0), Object::Real(0.0), Object::Real(0.0)]),
        ]
    } else {
        Vec::new()
    };

    // --- objekty PDF (streamy nekomprimované, `compress()` ich stlačí) ------
    let mut doc = Document::new();
    let fontfile_id = doc.add_object(Stream::new(Dictionary::new(), FONT_BYTES.to_vec()));
    let tounicode_id = doc.add_object(Stream::new(Dictionary::new(), to_unicode_cmap(&used).into_bytes()));
    let descriptor_id = doc.add_object(Object::Dictionary(Dictionary::from_iter([
        ("Type", Object::Name(b"FontDescriptor".to_vec())),
        ("FontName", Object::String(b"AAAAAA+Roboto".to_vec(), StringFormat::Literal)),
        ("Flags", Object::Integer(4)),
        ("FontBBox", Object::Array(vec![Object::Integer(-1000), Object::Integer(-1000), Object::Integer(2000), Object::Integer(2000)])),
        ("ItalicAngle", Object::Integer(0)),
        ("Ascent", Object::Integer(face.ascender() as i64 * 1000 / upem as i64)),
        ("Descent", Object::Integer(face.descender() as i64 * 1000 / upem as i64)),
        ("CapHeight", Object::Integer(711)), ("StemV", Object::Integer(90)),
        ("FontFile2", Object::Reference(fontfile_id)),
    ])));
    let mut w: Vec<Object> = Vec::new();
    for &g in used.keys() {
        w.push(Object::Integer(g as i64));
        w.push(Object::Array(vec![Object::Integer(adv(g) as i64)]));
    }
    let cidfont_id = doc.add_object(Object::Dictionary(Dictionary::from_iter([
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"CIDFontType2".to_vec())),
        ("BaseFont", Object::String(b"AAAAAA+Roboto".to_vec(), StringFormat::Literal)),
        ("CIDSystemInfo", Object::Dictionary(Dictionary::from_iter([("Registry", Object::String(b"Adobe".to_vec(), StringFormat::Literal)), ("Ordering", Object::String(b"Identity".to_vec(), StringFormat::Literal)), ("Supplement", Object::Integer(0))]))),
        ("FontDescriptor", Object::Reference(descriptor_id)),
        ("CIDToGIDMap", Object::Name(b"Identity".to_vec())),
        ("W", Object::Array(w)),
        ("DW", Object::Integer(1000)),
    ])));
    let font_id = doc.add_object(Object::Dictionary(Dictionary::from_iter([
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type0".to_vec())),
        ("BaseFont", Object::String(b"AAAAAA+Roboto".to_vec(), StringFormat::Literal)),
        ("Encoding", Object::Name(b"Identity-H".to_vec())),
        ("DescendantFonts", Object::Array(vec![Object::Reference(cidfont_id)])),
        ("ToUnicode", Object::Reference(tounicode_id)),
    ])));
    let mut page_ids: Vec<lopdf::ObjectId> = Vec::new();
    for page_ops in &pages {
        let mut ops: Vec<Operation> = marker_ops.clone();
        ops.extend(page_ops.iter().cloned());
        let content = Content { operations: ops }.encode()
            .map_err(|_| pdf_err(ERR_FAILED, "obsah stránky sa nepodarilo zostaviť"))?;
        let content_id = doc.add_object(Stream::new(Dictionary::new(), content));
        let page_id = doc.add_object(Object::Dictionary(Dictionary::from_iter([
            ("Type", Object::Name(b"Page".to_vec())),
            ("MediaBox", Object::Array(vec![Object::Integer(0), Object::Integer(0), Object::Integer(PAGE_W), Object::Integer(PAGE_H)])),
            ("Resources", Object::Dictionary(Dictionary::from_iter([("Font", Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(font_id))])))]))),
            ("Contents", Object::Reference(content_id)),
        ])));
        page_ids.push(page_id);
    }
    let pages_id = doc.add_object(Object::Dictionary(Dictionary::from_iter([
        ("Type", Object::Name(b"Pages".to_vec())),
        ("Kids", Object::Array(page_ids.iter().map(|id| Object::Reference(*id)).collect())),
        ("Count", Object::Integer(page_ids.len() as i64)),
    ])));
    let catalog_id = doc.add_object(Object::Dictionary(Dictionary::from_iter([
        ("Type", Object::Name(b"Catalog".to_vec())),
        ("Pages", Object::Reference(pages_id)),
    ])));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.compress();
    let mut out: Vec<u8> = Vec::new();
    doc.save_to(&mut out).map_err(|_| pdf_err(ERR_FAILED, "zapis PDF do pamäte zlyhal"))?;
    Ok(out)
}

/// `ToUnicode` CMap: CID → Unicode — bez neho extraktor vráti surové GID.
/// `chunks(100)` = strop ISO 32000 pre `beginbfchar`; nad U+FFFF surrogate.
fn to_unicode_cmap(used: &BTreeMap<u16, u32>) -> String {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let pairs: Vec<(u16, u32)> = used.iter().map(|(g, c)| (*g, *c)).collect();
    for chunk in pairs.chunks(100) {
        out.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (g, c) in chunk {
            let dst = if *c > 0xFFFF {
                let hi = 0xD800 + ((*c - 0x10000) >> 10);
                let lo = 0xDC00 + ((*c - 0x10000) & 0x3FF);
                format!("<{hi:04X}{lo:04X}>")
            } else {
                format!("<{c:04X}>")
            };
            out.push_str(&format!("<{g:04X}> {dst}\n"));
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out
}

/// Lomenie podľa **skutočných mier glyfov**; aritmetika celočíselná (D-35).
fn wrap_width(text: &str, max_pts: i64, size: i64, gid: &impl Fn(char) -> u16, adv: &impl Fn(u16) -> u16) -> Vec<String> {
    let unit = |c: char| adv(gid(c)) as i64 * size / 1000;
    let space = unit(' ');
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut width: i64 = 0;
    for word in text.split_whitespace() {
        let word_w: i64 = word.chars().map(unit).sum();
        if !current.is_empty() && width + space + word_w > max_pts {
            out.push(std::mem::take(&mut current));
            width = 0;
        }
        if !current.is_empty() {
            current.push(' ');
            width += space;
        }
        current.push_str(word);
        width += word_w;
    }
    if !current.is_empty() { out.push(current); }
    if out.is_empty() { out.push(String::new()); }
    out
}
