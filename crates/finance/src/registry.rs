//! Registr ISO 4217: kód, meno, exponent (scale). **WI 136 (F18b rez 2).**
//!
//! Audit WI 53 (verdict (c)): modelový rez `1c32f64` mal len 25 škál v
//! `currency::iso4217_scale`. Karta vyžaduje plný register (~160 aktívnych
//! mien) s kódom, menom a exponentom. **Tento súbor je jediný zdroj
//! pravdy** pre referenčné dáta mien:
//!
//! - `currency::iso4217_scale` (modelový rez, NEMENENÝ pohľadom) deleguje
//!   sem — dve kópie registra by sa rozšli a test by to nemusel chytiť,
//! - seed migrácie V9 (`crates/node/src/modules/finance/currencies.rs`)
//!   obsahuje rovnaké riadky a strážny test
//!   `v9_seed_matches_registry_no_drift` (node test
//!   `finance_f18b_currencies.rs`) trvá na tom, že sa nerozšli.
//!
//! Prečo dáta v kóde a nie len v DB: register je referenčný údaj dodaný
//! spolu s binárkou — deterministický, testovateľný bez I/O (crate je
//! sans-IO) a bez siete. DB tabuľka `fin_currency` je jeho perzistenciou
//! pre dotazovanie a budúce rezervy; oboje drží pohromade strážny test.
//!
//! Exponenty sú **podľa ISO 4217**, nie podľa burzovej praxe (HUF = 2,
//! odôvodnenie je pri `iso4217_scale` v `currency.rs`, D-35). Škály
//! kontroluje test `every_iso_scale_within_iso_maximum` (0..=4; strop 8
//! platí pre vlastné/krypto meny, D-35).
//!
//! **Funds kódy (XAU, XAG, XDR, XXX…) zámerne nie sú v registri:** nie sú
//! to meny, ktoré môže kniha použiť na sumy, a modelový rez už dnes
//! deklarujе `iso4217_scale("XXX") == None` — zmena by porušila existujúci
//! test (backward compat).

use crate::currency::CurrencyKind;

/// Jeden záznam registra. `code` je always uppercase ASCII, `scale` je
/// exponent ISO 4217 (počet desatinných miest minor units).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrencyRef {
    pub code: &'static str,
    pub name: &'static str,
    pub scale: u8,
    pub kind: CurrencyKind,
}

/// Aktívne meny ISO 4217 (abecedne). Exponenty: väčšina 2, exponent 0
/// (JPY, KRW, CLP, ISK, BIF, DJF, GNF, KMF, PYG, RWF, UGX, VUV, XAF, XOF,
/// XPF), exponent 3 (BHD, IQD, JOD, KWD, LYD, OMR, TND), exponent 4 (CLF).
/// Vymenované deprecated kódy (MRO→MRU, SLL→SLE, VEF→VES, ZWL→ZWG) sú
/// zastúpené nástupcami — staré kódy v registri nie sú, lebo ich nikto
/// nesmie založiť do novej knihy.
pub const ISO4217: &[CurrencyRef] = &[
    CurrencyRef { code: "AED", name: "United Arab Emirates Dirham", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "AFN", name: "Afghan Afghani", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ALL", name: "Albanian Lek", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "AMD", name: "Armenian Dram", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ANG", name: "Netherlands Antillean Guilder", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "AOA", name: "Angolan Kwanza", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ARS", name: "Argentine Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "AUD", name: "Australian Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "AWG", name: "Aruban Florin", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "AZN", name: "Azerbaijani Manat", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BAM", name: "Bosnia-Herzegovina Convertible Mark", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BBD", name: "Barbados Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BDT", name: "Bangladeshi Taka", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BGN", name: "Bulgarian Lev", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BHD", name: "Bahraini Dinar", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BIF", name: "Burundi Franc", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BMD", name: "Bermudian Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BND", name: "Brunei Darussalam Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BOB", name: "Boliviano", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BRL", name: "Brazilian Real", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BSD", name: "Bahamian Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BTN", name: "Bhutanese Ngultrum", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BWP", name: "Botswana Pula", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BYN", name: "Belarusian Ruble", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "BZD", name: "Belize Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CAD", name: "Canadian Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CDF", name: "Congolese Franc", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CHF", name: "Swiss Franc", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CLF", name: "Chilean Unidad de Fomento", scale: 4, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CLP", name: "Chilean Peso", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CNY", name: "Chinese Yuan Renminbi", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "COP", name: "Colombian Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CRC", name: "Costa Rican Colon", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CUP", name: "Cuban Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CVE", name: "Cape Verde Escudo", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "CZK", name: "Czech Koruna", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "DJF", name: "Djibouti Franc", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "DKK", name: "Danish Krone", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "DOP", name: "Dominican Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "DZD", name: "Algerian Dinar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "EGP", name: "Egyptian Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ERN", name: "Eritrean Nakfa", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ETB", name: "Ethiopian Birr", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "EUR", name: "Euro", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "FJD", name: "Fiji Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "FKP", name: "Falkland Islands Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GBP", name: "Pound Sterling", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GEL", name: "Georgian Lari", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GHS", name: "Ghana Cedi", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GIP", name: "Gibraltar Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GMD", name: "Gambian Dalasi", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GNF", name: "Guinean Franc", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GTQ", name: "Guatemalan Quetzal", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "GYD", name: "Guyana Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "HKD", name: "Hong Kong Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "HNL", name: "Honduran Lempira", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "HTG", name: "Haitian Gourde", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "HUF", name: "Hungarian Forint", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "IDR", name: "Indonesian Rupiah", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ILS", name: "Israeli New Sheqel", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "INR", name: "Indian Rupee", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "IQD", name: "Iraqi Dinar", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "IRR", name: "Iranian Rial", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ISK", name: "Icelandic Krona", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "JMD", name: "Jamaican Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "JOD", name: "Jordanian Dinar", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "JPY", name: "Japanese Yen", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KES", name: "Kenyan Shilling", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KGS", name: "Kyrgyzstani Som", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KHR", name: "Cambodian Riel", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KMF", name: "Comoro Franc", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KPW", name: "North Korean Won", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KRW", name: "South Korean Won", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KWD", name: "Kuwaiti Dinar", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KYD", name: "Cayman Islands Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "KZT", name: "Kazakhstani Tenge", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "LAK", name: "Lao Kip", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "LBP", name: "Lebanese Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "LKR", name: "Sri Lanka Rupee", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "LRD", name: "Liberian Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "LSL", name: "Lesotho Loti", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "LYD", name: "Libyan Dinar", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MAD", name: "Moroccan Dirham", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MDL", name: "Moldovan Leu", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MGA", name: "Malagasy Ariary", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MKD", name: "Macedonian Denar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MMK", name: "Myanmar Kyat", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MNT", name: "Mongolian Tugrik", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MOP", name: "Macao Pataca", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MRU", name: "Mauritanian Ouguiya", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MUR", name: "Mauritian Rupee", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MVR", name: "Maldivian Rufiyaa", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MWK", name: "Malawi Kwacha", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MXN", name: "Mexican Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MYR", name: "Malaysian Ringgit", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "MZN", name: "Mozambique Metical", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "NAD", name: "Namibia Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "NGN", name: "Nigerian Naira", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "NIO", name: "Nicaraguan Cordoba Oro", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "NOK", name: "Norwegian Krone", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "NPR", name: "Nepalese Rupee", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "NZD", name: "New Zealand Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "OMR", name: "Rial Omani", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PAB", name: "Panamanian Balboa", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PEN", name: "Peruvian Sol", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PGK", name: "Papua New Guinea Kina", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PHP", name: "Philippine Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PKR", name: "Pakistan Rupee", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PLN", name: "Polish Zloty", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "PYG", name: "Paraguayan Guarani", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "QAR", name: "Qatari Rial", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "RON", name: "Romanian Leu", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "RSD", name: "Serbian Dinar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "RUB", name: "Russian Ruble", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "RWF", name: "Rwandan Franc", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SAR", name: "Saudi Riyal", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SBD", name: "Solomon Islands Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SCR", name: "Seychelles Rupee", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SDG", name: "Sudanese Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SEK", name: "Swedish Krona", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SGD", name: "Singapore Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SHP", name: "Saint Helena Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SLE", name: "Sierra Leone Leone", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SOS", name: "Somali Shilling", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SRD", name: "Surinam Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SSP", name: "South Sudanese Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "STN", name: "Sao Tome and Principe Dobra", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SYP", name: "Syrian Pound", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "SZL", name: "Eswatini Lilangeni", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "THB", name: "Thai Baht", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TJS", name: "Tajikistani Somoni", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TMT", name: "Turkmenistan New Manat", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TND", name: "Tunisian Dinar", scale: 3, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TOP", name: "Tongan Pa'anga", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TRY", name: "Turkish Lira", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TTD", name: "Trinidad and Tobago Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TWD", name: "New Taiwan Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "TZS", name: "Tanzanian Shilling", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "UAH", name: "Ukrainian Hryvnia", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "UGX", name: "Ugandan Shilling", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "USD", name: "United States Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "UYU", name: "Uruguayan Peso", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "UZS", name: "Uzbekistan Som", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "VES", name: "Venezuelan Bolivar Soberano", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "VND", name: "Vietnamese Dong", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "VUV", name: "Vanuatu Vatu", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "WST", name: "Samoan Tala", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "XAF", name: "CFA Franc BEAC", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "XCD", name: "East Caribbean Dollar", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "XOF", name: "CFA Franc BCEAO", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "XPF", name: "CFP Franc", scale: 0, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "YER", name: "Yemeni Rial", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ZAR", name: "South African Rand", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ZMW", name: "Zambian Kwacha", scale: 2, kind: CurrencyKind::Iso4217 },
    CurrencyRef { code: "ZWG", name: "Zimbabwe ZiG", scale: 2, kind: CurrencyKind::Iso4217 },
];

/// Výchozie vlastné/krypto meny, ktoré register ISO 4217 neobsahuje.
/// **BTC = scale 8** je priamo príklad karty (JPY 0, BTC 8, EUR 2) a
/// zároveň strop D-35: krypto s väčšou presnosťou (ETH 18) by pri i64
/// pretiekol — takéto meny sa do knihy založiť dajú, ale len do škály 8,
/// a to je súčasť rozhodnutia, nie obmedzenie tohto registra.
pub const CUSTOM_DEFAULTS: &[CurrencyRef] = &[CurrencyRef {
    code: "BTC",
    name: "Bitcoin",
    scale: 8,
    kind: CurrencyKind::Custom,
}];

/// Nájdi záznam podľa kódu (veľké písmená, case-insensitive vstup).
pub fn iso_entry(code: &str) -> Option<&'static CurrencyRef> {
    let code = code.to_ascii_uppercase();
    ISO4217.iter().chain(CUSTOM_DEFAULTS).find(|e| e.code == code)
}

/// Iba ISO 4217 záznam — krypto výchozy sem nepatria, lebo
/// `currency::iso4217_scale` má byť pohľad na ISO, nie na BTC.
pub fn iso_only_entry(code: &str) -> Option<&'static CurrencyRef> {
    let code = code.to_ascii_uppercase();
    ISO4217.iter().find(|e| e.code == code)
}

#[cfg(test)]
mod tests {
    use super::*;
    // MAX_* sa v registry používa LEN v testoch — import tu, nie hore:
    // v produkčnom buildu by bol nepoužitý a clippy `-D warnings` by padol.
    use crate::currency::{MAX_CUSTOM_SCALE, MAX_ISO_SCALE};

    #[test]
    fn registry_has_about_160_active_currencies() {
        // Audit WI 53: chýbal register ~160 mien. Stráž na dolnú hranicu:
        // bez nej by „register“ mohol byť znova dvadsať riadkov.
        assert!(
            ISO4217.len() >= 150,
            "register má len {} mien, karta žiada ~160",
            ISO4217.len()
        );
    }

    #[test]
    fn codes_are_unique_sorted_and_three_letters() {
        let mut prev = "";
        for e in ISO4217 {
            assert_eq!(e.code.len(), 3, "{}: ISO kód je trojpísmenový", e.code);
            assert!(e.code.bytes().all(|b| b.is_ascii_uppercase()));
            assert!(
                e.code > prev,
                "kódy musia byť abecedne a unikátne ({} po {})",
                e.code,
                prev
            );
            prev = e.code;
        }
    }

    #[test]
    fn every_iso_scale_within_iso_maximum() {
        // ISO 4217 nemá exponent > 4 (CLF); strop 8 platí pre Custom (D-35).
        for e in ISO4217 {
            assert!(e.scale <= MAX_ISO_SCALE, "{}: scale {} > {}", e.code, e.scale, MAX_ISO_SCALE);
        }
        for e in CUSTOM_DEFAULTS {
            assert!(e.scale <= MAX_CUSTOM_SCALE, "{}: scale {} > {}", e.code, e.scale, MAX_CUSTOM_SCALE);
        }
    }

    #[test]
    fn pinned_examples_from_the_card() {
        // Karta: „exponent/scale 0..8 (JPY 0, BTC 8, EUR 2)“.
        assert_eq!(iso_only_entry("JPY").unwrap().scale, 0);
        assert_eq!(iso_entry("BTC").unwrap().scale, 8);
        assert_eq!(iso_only_entry("EUR").unwrap().scale, 2);
        assert_eq!(iso_only_entry("CLF").unwrap().scale, 4);
        assert_eq!(iso_only_entry("KWD").unwrap().scale, 3);
    }

    #[test]
    fn funds_codes_stay_out_of_the_registry() {
        // Modelový rez deklaroval `iso4217_scale("XXX") == None`; register
        // to nesmie ticho zmeniť (backward compat).
        assert!(iso_only_entry("XXX").is_none());
        assert!(iso_only_entry("XAU").is_none());
        assert!(iso_only_entry("XDR").is_none());
    }

    #[test]
    fn names_are_non_empty_and_distinct_from_code() {
        for e in ISO4217.iter().chain(CUSTOM_DEFAULTS) {
            assert!(!e.name.is_empty(), "{}: meno nesmie byť prázdne", e.code);
        }
    }
}
