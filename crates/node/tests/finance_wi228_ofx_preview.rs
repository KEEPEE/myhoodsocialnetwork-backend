#![cfg(feature = "module-finance")]
//! **WI 228 (F19, D-138):** testy náhľadu OFX importu — SGML 1.x aj XML 2.x,
//! dátumové tvary, mierka meny, FITID dedup, náhľad **bez zápisu**. Podklad:
//! doc 1019 §6 (OFX).
//!
//! **Všetky vstupy sú syntetické OFX texty** (rozhodnutie D-138: testy podľa
//! verejnej špecifikácie, nie na súborach exportovaných z MMEX; kód MMEX sa
//! nečítal — clean-room D-104). Žiadny zápis, žiadne ID, žiadna sieť.

use node::modules::finance_ofx::{
    preview_ofx, OfxError, OfxFormat, OfxRecord, OfxSettings, DEFAULT_MAX_OFX_RECORDS,
};

fn s(text: &str) -> &[u8] {
    text.as_bytes()
}

/// SGML obálka 1.x: hlavička `KLUC:hodnota`, sign-on a bankový message set s
/// transakciami `body` v `BANKTRANLIST`. `body` obsahuje len `<STMTTRN>` bloky.
fn sgml(body: &str) -> String {
    format!(
        "OFXHEADER:100\nDATA:OFX SGML\nSECURITY:NONE\nENCODING:UTF-8\nVERSION:100\n\
         OLDFILEUID:NONE\nNEWFILEUID:NONE\n\n<OFX>\n<SIGNONMSGSRSV1>\n<SONRS>\n<STATUS>\n\
         <CODE>0\n<SEVERITY>INFO\n</STATUS>\n<DTSERVER>20260103120000\n<LANGUAGE>eng\n\
         </SONRS>\n</SIGNONMSGSRSV1>\n<BANKMSGSRSV1>\n<STMTTRNRQ>\n<TRNUID>1001\n<STMTRS>\n\
         <CURDEF>\n<CURSYM>USD\n<CURRATE>1.000000\n</CURDEF>\n<BANKACCTFROM>\n<BANKID>1234\n\
         <ACCTID>5678\n<ACCTTYPE>CHECKING\n</BANKACCTFROM>\n<BANKTRANLIST>\n{body}\
         </BANKTRANLIST>\n<LEDGERBAL>\n<BALAMT>1000.00\n<DTBUSPNT>20260131\n</LEDGERBAL>\n\
         </STMTRS>\n</STMTTRNRQ>\n</BANKMSGSRSV1>\n</OFX>\n"
    )
}

/// XML obálka 2.x: deklarácia, namespace na `<OFX>`, všetky kontajnery
/// uzavierané. `body` obsahuje len `<STMTTRN>…</STMTTRN>` bloky.
fn xml(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<OFX \
         xmlns=\"http://ofx.net/types/2003/0x/2006-04-24\">\n<SIGNONMSGSRSV1><SONRS>\n\
         <STATUS><CODE>0</CODE><SEVERITY>INFO</SEVERITY></STATUS>\n\
         <DTSERVER>20260103120000</DTSERVER></SONRS></SIGNONMSGSRSV1>\n<BANKMSGSRSV1>\n\
         <STMTTRNRQ><TRNUID>1001</TRNUID><STMTRS>\n<CURDEF><CURSYM>USD</CURSYM></CURDEF>\n\
         <BANKACCTFROM><BANKID>1234</BANKID><ACCTID>5678</ACCTID>\n</BANKACCTFROM>\n\
         <BANKTRANLIST>\n{body}</BANKTRANLIST>\n<LEDGERBAL><BALAMT>1000.00</BALAMT>\n\
         </LEDGERBAL>\n</STMTRS></STMTTRNRQ></BANKMSGSRSV1>\n</OFX>\n"
    )
}

/// Jeden SGML `STMTTRN` s povinnými poľami; `extra` prídavné riadky.
fn trn_sgml(fitid: &str, date: &str, amount: &str, extra: &str) -> String {
    format!("<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>{date}\n<TRNAMT>{amount}\n<FITID>{fitid}\n{extra}</STMTTRN>\n")
}

/// Happy path OFX 1.x SGML: dve transakcie, `CURDEF` → USD, `LEDGERBAL`,
/// nepouzavierané značky, hodnota až po ďalší `<`.
#[test]
fn sgml_happy_path_dve_transakcie_curdef_a_ledgerbal() {
    let file = sgml(
        "<STMTTRN>\n<TRNTYPE>CREDIT\n<DTSTART>20260102\n<TRNAMT>1500.00\n<FITID>OFX-A1\n\
         <NAME>Zamestnavatel\n<MEMO>Mzda\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260105\n<TRNAMT>-42.50\n<FITID>OFX-A2\n\
         <NAME>Pekaren\n</STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.format, OfxFormat::Sgml, "prvá riadka je `OFXHEADER:`");
    assert_eq!(p.currency.as_deref(), Some("USD"));
    assert_eq!(p.total_records, 2);
    assert_eq!(p.records.len(), 2);
    assert!(p.errors.is_empty(), "žiadne chyby záznamov: {:?}", p.errors);
    assert!(p.warnings.is_empty(), "žiadne varovania: {:?}", p.warnings);

    let r = &p.records[0];
    assert_eq!((r.record_no, r.year, r.month, r.day), (1, 2026, 1, 2));
    assert_eq!(r.amount_i64, 150_000, "`1500.00` → 150000 minor units");
    assert_eq!(r.trntype, "CREDIT");
    assert_eq!(r.fitid, "OFX-A1");
    assert_eq!(r.name, "Zamestnavatel");
    assert_eq!(r.memo, "Mzda");

    assert_eq!(p.records[1].record_no, 2);
    assert_eq!(p.records[1].amount_i64, -4250);
    assert_eq!(p.records[1].memo, "", "`MEMO` v súbore nie je");
    assert_eq!(p.income_total_i64, 150_000);
    assert_eq!(p.expense_total_i64, -4250);
    assert_eq!(
        p.ledger_balance_i64,
        Some(100_000),
        "`BALAMT` cez ten istý parser"
    );
}

/// Happy path OFX 2.x XML: **rovnaké dáta** ako SGML test, ale s
/// uzavieranými značkami a namespace — jeden parser, dva tvary.
#[test]
fn xml_happy_path_rovake_data_uzavierane_znacky() {
    let file = xml(
        "<STMTTRN><TRNTYPE>CREDIT</TRNTYPE><DTSTART>20260102</DTSTART>\n\
         <TRNAMT>1500.00</TRNAMT><FITID>OFX-A1</FITID><NAME>Zamestnavatel</NAME>\n\
         <MEMO>Mzda</MEMO></STMTTRN>\n\
         <STMTTRN><TRNTYPE>DEBIT</TRNTYPE><DTSTART>20260105</DTSTART>\n\
         <TRNAMT>-42.50</TRNAMT><FITID>OFX-A2</FITID><NAME>Pekaren</NAME></STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.format, OfxFormat::Xml, "`<?xml` → XML");
    assert_eq!(p.currency.as_deref(), Some("USD"));
    assert_eq!(p.total_records, 2);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    assert_eq!(
        p.records[0],
        OfxRecord {
            record_no: 1,
            year: 2026,
            month: 1,
            day: 2,
            amount_i64: 150_000,
            trntype: "CREDIT".to_string(),
            fitid: "OFX-A1".to_string(),
            name: "Zamestnavatel".to_string(),
            memo: "Mzda".to_string(),
        },
        "XML a SGML musia dať ten istý záznam"
    );
    assert_eq!(p.income_total_i64, 150_000);
    assert_eq!(p.expense_total_i64, -4250);
    assert_eq!(p.ledger_balance_i64, Some(100_000));
}

/// Nulová suma je platná hodnota (D-135): `TRNAMT:0.00` → záznam so sumou 0,
/// ktorý sa do súčtov nepromítne.
#[test]
fn nulova_suma_platny_zaznam_a_nescita_sa() {
    let file = sgml(&trn_sgml("Z1", "20260107", "0.00", "<NAME>Prevod\n"));
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, 0);
    assert_eq!(p.income_total_i64, 0, "nula sa nesčíta");
    assert_eq!(p.expense_total_i64, 0);
}

/// Záporná suma je platná hodnota (D-135) a ide do výdajov, nie do chýb.
#[test]
fn zaporna_suma_platny_zaznam_ide_do_vydajov() {
    let file = sgml(&trn_sgml("Z2", "20260108", "-1234.56", "<NAME>Dan\n"));
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[0].amount_i64, -123_456);
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, -123_456);
}

/// Duplicitný `FITID` v tom istom súbore = varovanie, nie chyba; oba záznamy
/// ostávajú v náhľade (dedup voči knihe rieši až F19d).
#[test]
fn duplicitny_fitid_varovanie_a_obazaznamyostavaju() {
    let file = sgml(&format!(
        "{}{}",
        trn_sgml("DUP-1", "20260109", "-10.00", ""),
        trn_sgml("DUP-1", "20260110", "-20.00", "")
    ));
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 2);
    assert_eq!(p.records.len(), 2, "oba záznamy ostávajú");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(
        p.warnings
            .iter()
            .filter(|w| w.starts_with("ofx_duplicate_fitid"))
            .count(),
        1,
        "práve jedno varovanie: {:?}",
        p.warnings
    );
    let w = p
        .warnings
        .iter()
        .find(|w| w.starts_with("ofx_duplicate_fitid"))
        .expect("varovanie");
    assert!(w.contains("DUP-1"), "varovanie menuje FITID: {w}");
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, -3000, "súčty počítajú oba záznamy");
}

/// Chýbajúci (alebo prázdny) `FITID` je chyba záznamu — bez neho nemá F19d
/// čo deduplikovať. Záznam vypadáva zo zoznamu aj zo súčtov.
#[test]
fn chybajuci_fitid_ofx_missing_fitid() {
    let file = sgml(
        "<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260111\n<TRNAMT>-5.00\n<NAME>Bez ID\n\
         </STMTTRN>\n<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260112\n<TRNAMT>-7.00\n\
         <FITID>\n</STMTTRN>\n<STMTTRN>\n<TRNTYPE>CREDIT\n<DTSTART>20260113\n\
         <TRNAMT>9.00\n<FITID>OK-1\n</STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 3, "počítajú sa aj chybné bloky");
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].fitid, "OK-1");
    assert_eq!(p.errors.len(), 2);
    for no in [1, 2] {
        assert_eq!(p.errors[no - 1].code, "ofx_missing_fitid", "{:?}", p.errors);
        assert_eq!(p.errors[no - 1].record_no, no);
    }
    assert_eq!(p.income_total_i64, 900);
    assert_eq!(p.expense_total_i64, 0, "chybné záznamy sa nesčítavajú");
}

/// Dátumové tvary OFX: `YYYYMMDD`, s častim, so zlomkom a pásmom v zátvorkách,
/// `Z`, `±HHMM`. Rok/mesiac/deň sú to podstatné — čas a pásmo sa ignorujú.
/// Zlý dátum (mesiac 13) a chýbajúci `DTSTART` sú `ofx_bad_date`.
#[test]
fn datumove_tvary_a_zly_datum_ofx_bad_date() {
    let file = sgml(
        "<STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260102\n<TRNAMT>1.00\n<FITID>D1\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260102123045\n<TRNAMT>1.00\n<FITID>D2\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260102.5[+0:EST]\n<TRNAMT>1.00\n<FITID>D3\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260102-0500\n<TRNAMT>1.00\n<FITID>D4\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260102Z\n<TRNAMT>1.00\n<FITID>D5\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20261345\n<TRNAMT>1.00\n<FITID>D6\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260230\n<TRNAMT>1.00\n<FITID>D7\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>OTHER\n<TRNAMT>1.00\n<FITID>D8\n</STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 8);
    assert_eq!(p.records.len(), 5, "päť platných dátumových tvarov");
    for r in &p.records {
        assert_eq!(
            (r.year, r.month, r.day),
            (2026, 1, 2),
            "čas a pásmo sa ignorujú"
        );
    }
    assert_eq!(p.errors.len(), 3, "{:?}", p.errors);
    assert_eq!(p.errors[0].code, "ofx_bad_date");
    assert_eq!(p.errors[0].record_no, 6, "mesiac 13");
    assert_eq!(p.errors[1].code, "ofx_bad_date");
    assert_eq!(p.errors[1].record_no, 7, "30. február");
    assert_eq!(p.errors[2].code, "ofx_bad_date");
    assert_eq!(p.errors[2].record_no, 8, "bez `DTSTART` je tiež zlý dátum");
    assert!(
        p.errors[2].detail.contains("DTSTART"),
        "detail menuje pole: {:?}",
        p.errors[2]
    );
    assert_eq!(p.income_total_i64, 500);
}

/// Mierka meny je parameter (D-135): 0, 3 a 2 desatinné miesta dávajú rôzne
/// minor units; 9 je mimo rozsahu → `ofx_bad_scale`.
#[test]
fn mierka_meny_0_2_3_a_9_ofx_bad_scale() {
    // 3 desatinné miesta: `1500.000` → 1 500 000
    let file = sgml(&trn_sgml("S1", "20260114", "1500.000", ""));
    let settings = OfxSettings {
        currency_scale: 3,
        ..OfxSettings::default()
    };
    let p = preview_ofx(s(&file), &settings).expect("mierka 3 musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].amount_i64, 1_500_000);

    // 0 desatinných miest: `1500` je platných, `1500.000` je nad mierku
    let settings = OfxSettings {
        currency_scale: 0,
        ..OfxSettings::default()
    };
    let whole = sgml(&trn_sgml("S0", "20260114", "1500", ""));
    let p = preview_ofx(s(&whole), &settings).expect("mierka 0 musí prejsť");
    assert_eq!(p.records[0].amount_i64, 1500);
    let p = preview_ofx(s(&file), &settings).expect("mierka 0 musí prejsť");
    assert!(p.records.is_empty(), "tri desatinné miesta pri mierke 0");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "ofx_amount_precision", "{:?}", p.errors);

    // 2 (default): `1500.000` je tiež nad mierku
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("mierka 2 musí prejsť");
    assert_eq!(p.errors[0].code, "ofx_amount_precision");
    assert_eq!(
        OfxSettings::default().currency_scale,
        2,
        "default mierky je 2"
    );

    // 9 je mimo rozsahu 0..=4 → štrukturálna chyba, nie chyba záznamu
    let settings = OfxSettings {
        currency_scale: 9,
        ..OfxSettings::default()
    };
    let e = preview_ofx(s(&file), &settings).expect_err("mierka 9 musí zlyhať");
    assert_eq!(e, OfxError::BadScale { value: 9 }, "{e}");
    assert!(e.to_string().starts_with("ofx_bad_scale"));
}

/// Text, ktorý nie je OFX, a prázdny vstup — obe štrukturálne chyby.
#[test]
fn nie_ofx_a_prazdny_vstup() {
    let e = preview_ofx(
        s("Hello, this is a bank statement.\n"),
        &OfxSettings::default(),
    )
    .expect_err("text bez OFX znakí musí zlyhať");
    assert_eq!(e, OfxError::NotOfx, "{e}");
    assert!(e.to_string().starts_with("ofx_not_ofx"));

    for empty in ["", "   \n\n\t\n"] {
        let e = preview_ofx(s(empty), &OfxSettings::default()).expect_err("prázdny vstup");
        assert_eq!(e, OfxError::Empty, "{e}");
        assert!(e.to_string().starts_with("ofx_empty"));
    }
}

/// Nepodporovaný message set (`SECMFMSGSRSV1`) = varovanie; jeho `<STMTTRN>`
/// sa nespracúva, bankové transakcie v tom istom súbore áno.
#[test]
fn nepodporovany_msgset_varovanie_bank_transakcie_spracovane() {
    let file = sgml(&trn_sgml("B-1", "20260115", "-3.00", ""))
        + "<SECMFMSGSRSV1>\n<SECSYNCRQ>\n<SECSTMTTRNRQ>\n<STMTRS>\n<CURDEF>\n<CURSYM>EUR\n\
          </CURDEF>\n<STMTTRN>\n<TRNTYPE>BUY\n<DTSTART>20260116\n<TRNAMT>-999.00\n\
          <FITID>SEC-1\n</STMTTRN>\n</STMTRS>\n</SECSTMTTRNRQ>\n</SECSYNCRQ>\n\
          </SECMFMSGSRSV1>\n";
    let file = file.replace("</OFX>\n", "");
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 1, "cenné transakcie sa nepočítajú");
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].fitid, "B-1");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("ofx_unsupported_msgset") && w.contains("SECMFMSGSRSV1")),
        "musí varovať a menovať značku: {:?}",
        p.warnings
    );
    assert_eq!(
        p.currency.as_deref(),
        Some("USD"),
        "statementová menu je z bankového setu"
    );
}

/// Dva `STMTRS` s rôznou `CURSYM` → `ofx_multi_currency`; záznamy z oboch
/// sa spracujú s tou istou mierkou (mierka je nastavenie volajúceho).
#[test]
fn viac_stmtrs_rozne_curdef_ofx_multi_currency() {
    let file = "OFXHEADER:100\nDATA:OFX SGML\n\n<OFX>\n<BANKMSGSRSV1>\n<STMTTRNRQ>\n<STMTRS>\n\
                <CURDEF>\n<CURSYM>USD\n</CURDEF>\n<BANKTRANLIST>\n\
                <STMTTRN>\n<TRNTYPE>CREDIT\n<DTSTART>20260117\n<TRNAMT>10.00\n<FITID>M-1\n\
                </STMTTRN>\n</BANKTRANLIST>\n<LEDGERBAL>\n<BALAMT>11.00\n</LEDGERBAL>\n</STMTRS>\n\
                </STMTTRNRQ>\n<STMTTRNRQ>\n<STMTRS>\n<CURDEF>EUR\n<BANKTRANLIST>\n\
                <STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260118\n<TRNAMT>-20.00\n<FITID>M-2\n\
                </STMTTRN>\n</BANKTRANLIST>\n<LEDGERBAL>\n<BALAMT>-20.00\n</LEDGERBAL>\n</STMTRS>\n\
                </STMTTRNRQ>\n</BANKMSGSRSV1>\n</OFX>\n";
    let p = preview_ofx(s(file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 2, "záznamy sú zo všetkých STMTRS");
    assert_eq!(p.records.len(), 2);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.currency.as_deref(), Some("USD"), "prvá deklarovaná menu");
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("ofx_multi_currency") && w.contains("EUR") && w.contains("USD")),
        "varovanie menuje obe meny: {:?}",
        p.warnings
    );
    assert_eq!(p.income_total_i64, 1000);
    assert_eq!(p.expense_total_i64, -2000, "rovnaká mierka pre oba STMTRS");
    assert_eq!(
        p.ledger_balance_i64,
        Some(-2000),
        "platí posledný prečítaný BALAMT"
    );
}

/// Strop záznamov: nad limit = `ofx_too_many_records`, limit presne = v poriadku.
#[test]
fn strop_zaznamov_ofx_too_many_records() {
    let file = sgml(&format!(
        "{}{}{}",
        trn_sgml("L1", "20260119", "-1.00", ""),
        trn_sgml("L2", "20260120", "-2.00", ""),
        trn_sgml("L3", "20260121", "-3.00", "")
    ));
    let settings = OfxSettings {
        max_records: 2,
        ..OfxSettings::default()
    };
    let e = preview_ofx(s(&file), &settings).expect_err("3 > limit 2 musí zlyhať");
    assert_eq!(e, OfxError::TooManyRecords { limit: 2 }, "{e}");
    assert!(e.to_string().starts_with("ofx_too_many_records"));

    let settings = OfxSettings {
        max_records: 3,
        ..OfxSettings::default()
    };
    let p = preview_ofx(s(&file), &settings).expect("limit 3 musí prejsť");
    assert_eq!(p.total_records, 3);
    assert_eq!(DEFAULT_MAX_OFX_RECORDS, 100_000);
    assert_eq!(OfxSettings::default().max_records, DEFAULT_MAX_OFX_RECORDS);
}

/// Samouzavretá `<MEMO/>` v XML aj SGML = prázdna hodnota; `STMTTRN` bez
/// hodnôt je platný záznam s prázdnymi textovými poľami.
#[test]
fn samouzavreta_znacka_a_znacky_bez_hodnoty() {
    let xml_file = xml(
        "<STMTTRN><TRNTYPE>OTHER</TRNTYPE><DTSTART>20260122</DTSTART>\n\
         <TRNAMT>4.00</TRNAMT><FITID>E-1</FITID><NAME/><MEMO/></STMTTRN>\n",
    );
    let p = preview_ofx(s(&xml_file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[0].name, "", "`<NAME/>` je prázdna hodnota");
    assert_eq!(p.records[0].memo, "", "`<MEMO/>` je prázdna hodnota");
    assert_eq!(p.records[0].trntype, "OTHER");

    // SGML: značka bez hodnoty (hneď ďalšia značka)
    let sgml_file = sgml(
        "<STMTTRN>\n<TRNTYPE>OTHER\n<DTSTART>20260123\n<TRNAMT>5.00\n<FITID>E-2\n<NAME>\n\
         <MEMO>\n</STMTTRN>\n",
    );
    let p = preview_ofx(s(&sgml_file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[0].name, "");
    assert_eq!(p.records[0].memo, "");
    assert_eq!(p.records[0].amount_i64, 500);
}

/// Determinizmus: dva rovnaké vstupy dajú rovnaký náhľad. BOM sa strpýva,
/// CRLF sa toleruje — výstup je zhodný s LF verziou bez BOMu.
#[test]
fn determinizmus_a_bom_crlf() {
    let body = "<STMTTRN>\n<TRNTYPE>CREDIT\n<DTSTART>20260124\n<TRNAMT>12.34\n<FITID>T-1\n\
                <NAME>Dar\n</STMTTRN>\n";
    let lf = sgml(body);
    let first = preview_ofx(s(&lf), &OfxSettings::default()).expect("náhľad musí prejsť");
    let second = preview_ofx(s(&lf), &OfxSettings::default()).expect("druhý priechod");
    assert_eq!(first, second, "náhľad je deterministický");

    let crlf = lf.replace('\n', "\r\n");
    let bom_crlf = format!("\u{feff}{crlf}");
    let p = preview_ofx(s(&bom_crlf), &OfxSettings::default()).expect("BOM + CRLF musí prejsť");
    assert_eq!(p.format, OfxFormat::Sgml, "BOM nesmie rozhodovať o tvare");
    assert_eq!(p, first, "BOM a CRLF nemenia výstup");
    assert_eq!(p.records[0].amount_i64, 1234);
}

/// Neplatné UTF-8 je menovitá chyba — deklarované kódovanie sa v tomto reze
/// neprepráva a žiadne lossy nahradenie.
#[test]
fn neplatne_utf8_ofx_not_utf8() {
    let mut bytes: Vec<u8> = b"OFXHEADER:100\nDATA:OFX SGML\n\n<OFX>\n<BANKMSGSRSV1>\n\
                             <STMTRS>\n<BANKTRANLIST>\n<STMTTRN>\n<DTSTART>20260125\n\
                             <TRNAMT>1.00\n<FITID>U-1\n<NAME>"
        .to_vec();
    bytes.push(0xFF);
    bytes.extend_from_slice(b"\n</STMTTRN>\n</BANKTRANLIST>\n</STMTRS>\n</BANKMSGSRSV1>\n</OFX>\n");
    let e = preview_ofx(&bytes, &OfxSettings::default()).expect_err("neplatná UTF-8 musí zlyhať");
    assert_eq!(e, OfxError::NotUtf8, "{e}");
    assert!(e.to_string().starts_with("ofx_not_utf8"));
}

/// Neplatný `BALAMT` je varovanie `ofx_bad_ledger_balance`, nie chyba —
/// transakcie náhľad nestrácajú a ledger zostáva `None`.
#[test]
fn neplatny_ledgerbal_varovanie_zaznamyostavaju() {
    let file = sgml(&trn_sgml("LB-1", "20260126", "-6.00", "")).replace(
        "<BALAMT>1000.00",
        "<BALAMT>1.000,00", // grupovanie nesedí s desatinnou bodkou
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.ledger_balance_i64, None);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("ofx_bad_ledger_balance")),
        "musí varovať: {:?}",
        p.warnings
    );
}

/// XML entity sa rozbalia — bankové `NAME` bežne escapujú `&`; neznáma
/// entita ostáva tak, ako ju napísal súbor.
#[test]
fn entity_v_name_a_memo_sa_rozbalia() {
    let file = xml(
        "<STMTTRN><TRNTYPE>DEBIT</TRNTYPE><DTSTART>20260127</DTSTART>\n\
         <TRNAMT>-2.50</TRNAMT><FITID>EN-1</FITID>\n\
         <NAME>Black &amp; Decker</NAME><MEMO>&#65;&unknown;</MEMO></STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert_eq!(p.records[0].name, "Black & Decker");
    assert_eq!(p.records[0].memo, "A&unknown;", "neznáma entita ostáva");
}

/// Transakcia s vlastnou `CURRENCY` odlišnou od statementovej menu varuje
/// `ofx_transaction_currency_ignored`; zhodná menu nevaruje vôbec.
#[test]
fn currency_transakcie_ina_varovanie_zhodna_nevaruje() {
    let file = sgml(
        "<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260128\n<TRNAMT>-8.00\n<FITID>CU-1\n\
         <CURRENCY>\n<CURSYM>EUR\n<CURRATE>1.080000\n</CURRENCY>\n</STMTTRN>\n\
         <STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260129\n<TRNAMT>-9.00\n<FITID>CU-2\n\
         <CURRENCY>\n<CURSYM>USD\n<CURRATE>1.000000\n</CURRENCY>\n</STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.records.len(), 2);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    let ignored: Vec<&String> = p
        .warnings
        .iter()
        .filter(|w| w.starts_with("ofx_transaction_currency_ignored"))
        .collect();
    assert_eq!(
        ignored.len(),
        1,
        "len odlišná menu varuje: {:?}",
        p.warnings
    );
    assert!(
        ignored[0].contains("EUR") && ignored[0].contains("USD"),
        "{}",
        ignored[0]
    );
    assert_eq!(
        p.currency.as_deref(),
        Some("USD"),
        "statementová menu neprepísaná"
    );
    assert_eq!(p.expense_total_i64, -1700, "bez prekladu kurzom (F19d)");
}

/// Ploché `CURDEF` (`<CURDEF>USD`) je bežný zápis OFX 1.x — ten istý
/// výsledok ako hniezdené `<CURSYM>`.
#[test]
fn ploche_curdef_a_hniezdene_cursym_rovny_vysledok() {
    let flat = sgml(&trn_sgml("CD-1", "20260130", "-1.00", "")).replace(
        "<CURDEF>\n<CURSYM>USD\n<CURRATE>1.000000\n</CURDEF>",
        "<CURDEF>USD\n",
    );
    let p = preview_ofx(s(&flat), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.currency.as_deref(), Some("USD"));
    assert_eq!(p.records.len(), 1);
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
}

/// Chýbajúci `TRNAMT` je chyba záznamu `ofx_missing_amount`; záznam sa
/// nesčíta a `total_records` ho počíta.
#[test]
fn chybajuci_trnamt_ofx_missing_amount() {
    let file = sgml("<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260131\n<FITID>NA-1\n</STMTTRN>\n");
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.total_records, 1);
    assert!(p.records.is_empty());
    assert_eq!(p.errors.len(), 1);
    assert_eq!(p.errors[0].code, "ofx_missing_amount");
    assert_eq!(p.errors[0].record_no, 1);
    assert_eq!(p.income_total_i64, 0);
    assert_eq!(p.expense_total_i64, 0);
}

/// XML bez hlavičky a bez `<?xml`, len koreň `<OFX` (veľkosť písmen
/// nerozhoduje) je platný XML tvar; `OfxFormat::as_str` je kanonický názov.
#[test]
fn koren_ofx_bez_deklaracie_detekcia_a_as_str() {
    let file = "<OFX>\n<BANKMSGSRSV1>\n<STMTRS>\n<BANKTRANLIST>\n\
                <STMTTRN>\n<TRNTYPE>CREDIT\n<DTSTART>20260201\n<TRNAMT>3.00\n<FITID>X-1\n\
                </STMTTRN>\n</BANKTRANLIST>\n</STMTRS>\n</BANKMSGSRSV1>\n</OFX>\n";
    let p = preview_ofx(s(file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert_eq!(p.format, OfxFormat::Xml);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.currency, None, "súbor menu nedeklaruje");
    assert_eq!(p.ledger_balance_i64, None, "bez LEDGERBAL");
    assert_eq!(OfxFormat::Sgml.as_str(), "SGML");
    assert_eq!(OfxFormat::Xml.as_str(), "XML");
}

/// Sign-on message set nie je nepodporovaný message set — v každom súbore
/// by varoval zbytočne. `PAYEE` sa číta, ale `NAME` neprepisuje.
#[test]
fn signon_nevaruje_a_payee_name_neprepise() {
    let file = sgml(
        "<STMTTRN>\n<TRNTYPE>DEBIT\n<DTSTART>20260202\n<TRNAMT>-4.00\n<FITID>PN-1\n\
         <PAYEE>Pekareň Bratislava\n</STMTTRN>\n",
    );
    let p = preview_ofx(s(&file), &OfxSettings::default()).expect("náhľad musí prejsť");
    assert!(p.errors.is_empty(), "{:?}", p.errors);
    assert!(
        !p.warnings
            .iter()
            .any(|w| w.starts_with("ofx_unsupported_msgset")),
        "sign-on nesmie varovať: {:?}",
        p.warnings
    );
    assert_eq!(
        p.records[0].name, "",
        "prázdne `NAME` sa `PAYEE` neprepisuje"
    );
}
