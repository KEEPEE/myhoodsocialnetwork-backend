//! `Currency` — kód, škála, druh. Konštrukcia odmieta scale > 8 pre
//! vlastné a krypto meny (chyba, nie panic — D-35).

use core::fmt;

/// Druh meny. `Iso4217` = štátna mena, škála = exponent ISO 4217.
/// `Custom` = vlastná / krypto mena (BTC, ETH, token…) — pre ňu platí
/// strop 8 desatinných miest z D-35.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CurrencyKind {
    Iso4217,
    Custom,
}

/// Strop desatinných miest pre vlastné a krypto meny. **Strop je súčasť
/// rozhodnutia D-35:** (2⁶³−1)/10⁸ = 9,22·10¹⁰ jednotiek stačí; 18 miest
/// (wei) by pri i64 pretieklo.
pub const MAX_CUSTOM_SCALE: u8 = 8;

/// Strop pre ISO 4217: najväčší exponent, ktorý ISO 4217 má, je 4 (CLF).
/// Nie je to vlastná vymoženosť — žiadna mena v ISO 4217 nemá exponent > 4.
pub const MAX_ISO_SCALE: u8 = 4;

/// Mena: kód + škála (počet desatinných miest minor units) + druh.
///
/// Škála sa ukladá ako `u8`, lebo záporná škála je neplatná — konštruktor
/// [`Currency::new`] ju berie ako `i8` a zápornú odmietne chybou.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Currency {
    /// Veľkými písmenami, ASCII (EUR, CZK, BTC…).
    pub code: String,
    /// Počet desatinných miest. `amount_minor` je v jednotkách 10⁻ˢᶜᵃˡᵉ.
    pub scale: u8,
    pub kind: CurrencyKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrencyError {
    EmptyCode,
    /// Kód musí byť 3 písmená (ISO) resp. 3..=8 písmen (Custom), ASCII A-Z.
    InvalidCode(String),
    /// Záporná škála — nedáva zmysel, odmieta sa (test požadovaný zadaním).
    NegativeScale(i8),
    /// Scale > 8 pre Custom (D-35), scale > 4 pre ISO 4217.
    ScaleTooLarge {
        code: String,
        got: i8,
        max: u8,
    },
}

impl fmt::Display for CurrencyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CurrencyError::EmptyCode => write!(f, "prázdny kód meny"),
            CurrencyError::InvalidCode(c) => write!(f, "neplatný kód meny: {c:?}"),
            CurrencyError::NegativeScale(s) => write!(f, "záporná škála: {s}"),
            CurrencyError::ScaleTooLarge { code, got, max } => write!(
                f,
                "škála {got} pre {code} presahuje maximum {max} \
                 (D-35: vlastné/krypto meny max 8 desatinných miest)"
            ),
        }
    }
}

impl std::error::Error for CurrencyError {}

impl Currency {
    /// Konštruuje menu. Kód sa normalizuje na veľké písmená.
    ///
    /// Odmietne: prázdny/neplatný kód, **zápornú škálu**, a **scale > 8 pre
    /// Custom** (chyba, nie panic — D-35). Pre ISO 4217 navyše scale > 4
    /// (maximum exponentu v ISO 4217, CLF = 4).
    pub fn new(code: &str, scale: i8, kind: CurrencyKind) -> Result<Self, CurrencyError> {
        if code.is_empty() {
            return Err(CurrencyError::EmptyCode);
        }
        let code = code.to_ascii_uppercase();
        if !code.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(CurrencyError::InvalidCode(code));
        }
        match kind {
            // ISO 4217 je striktne trojpísmenový.
            CurrencyKind::Iso4217 if code.len() != 3 => {
                return Err(CurrencyError::InvalidCode(code))
            }
            // Krypto tickery bývajú 3..=8 písmen (BTC, DOGE, SHIB…).
            CurrencyKind::Custom if !(3..=8).contains(&code.len()) => {
                return Err(CurrencyError::InvalidCode(code))
            }
            _ => {}
        }
        if scale < 0 {
            return Err(CurrencyError::NegativeScale(scale));
        }
        let max = match kind {
            CurrencyKind::Custom => MAX_CUSTOM_SCALE,
            CurrencyKind::Iso4217 => MAX_ISO_SCALE,
        };
        if scale > max as i8 {
            return Err(CurrencyError::ScaleTooLarge {
                code,
                got: scale,
                max,
            });
        }
        Ok(Currency {
            code,
            scale: scale as u8,
            kind,
        })
    }

    /// ISO 4217 mena zo registra škál ([`iso4217_scale`]); `None` pre kód
    /// mimo registra.
    pub fn iso(code: &str) -> Option<Self> {
        let scale = iso4217_scale(code)?;
        Self::new(code, scale as i8, CurrencyKind::Iso4217).ok()
    }

    /// Vlastná / krypto mena. `scale > 8` → chyba (D-35), nie panic.
    pub fn custom(code: &str, scale: u8) -> Result<Self, CurrencyError> {
        Self::new(code, scale as i8, CurrencyKind::Custom)
    }

    /// Znamená rovnakú menu (kód + škála + druh musia sedieť naraz —
    /// inak by „rovnaká“ mena s inou škálou mierila inými jednotkami).
    pub fn is_same(&self, other: &Currency) -> bool {
        self.code == other.code && self.scale == other.scale && self.kind == other.kind
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)
    }
}

/// Registr ISO 4217 škál. Pôvodný modelový rez (MYHSN-77) obsahoval len
/// meny, ktoré reálne používame (EUR, CZK, PLN, GBP, USD, HUF, RON, CHF,
/// SEK, NOK, DKK, UAH, RSD, BAM, TRY, AUD, CAD) + ukážky ostatných
/// exponentov ISO 4217 (JPY 0, BHD/KWD 3, CLF 4), aby model nebol naučený
/// na „všetko má 2“.
///
/// **WI 136 (F18b rez 2):** funkcia deleguje na plný register
/// [`crate::registry::ISO4217`] (~160 aktívnych mien). Dáta sú v
/// `registry.rs` — **jediný zdroj pravdy**; dve kópie registra by sa
/// rozšli a test by to nemusel chytiť. Správanie existujúcich kódov je
/// zachované (EUR/CZK/… 2, JPY/KRW 0, BHD/KWD 3, CLF 4, `XXX` => `None`);
/// len kódy, ktoré predtým vracali `None`, dnes vracajú svoju ISO škálu —
/// to je predmet karty, nie zmena formátu.
///
/// **HUF — ISO vs. burzová prax:** burza obchoduje HUF s 0 desatinnými
/// miestami, ale **ISO 4217 má exponent 2**. D-35 hovorí „škála podľa
/// ISO 4217“ → registrujeme 2. Zobrazenie bez desatinných miest je otázka
/// UI vrstvy F18a, nie zmeny škály v úložisku; tichá odchýlka od ISO by
/// rozbila round-trip s ľubovoľným ISO dátovým zdrojom.
pub fn iso4217_scale(code: &str) -> Option<u8> {
    crate::registry::iso_only_entry(code).map(|e| e.scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_scale_9_is_error_not_panic() {
        // D-35: strop 8 je súčasť rozhodnutia.
        let e = Currency::new("TKN", 9, CurrencyKind::Custom).unwrap_err();
        assert_eq!(
            e,
            CurrencyError::ScaleTooLarge {
                code: "TKN".into(),
                got: 9,
                max: 8
            }
        );
    }

    #[test]
    fn custom_scale_8_is_allowed() {
        let c = Currency::custom("BTC", 8).unwrap();
        assert_eq!(c.scale, 8);
        assert_eq!(c.kind, CurrencyKind::Custom);
    }

    #[test]
    fn negative_scale_is_rejected() {
        assert_eq!(
            Currency::new("EUR", -1, CurrencyKind::Iso4217),
            Err(CurrencyError::NegativeScale(-1))
        );
        assert_eq!(
            Currency::new("TKN", -8, CurrencyKind::Custom),
            Err(CurrencyError::NegativeScale(-8))
        );
    }

    #[test]
    fn iso_scale_above_four_rejected() {
        // ISO 4217 nemá exponent > 4 (CLF = 4 je maximum).
        assert!(matches!(
            Currency::new("EUR", 5, CurrencyKind::Iso4217),
            Err(CurrencyError::ScaleTooLarge { .. })
        ));
    }

    #[test]
    fn registry_has_all_required_currencies_with_iso_scales() {
        // Škály berieme z ISO 4217 — CZK a HUF majú 2, nie 0.
        let required = [
            ("EUR", 2),
            ("CZK", 2),
            ("PLN", 2),
            ("GBP", 2),
            ("USD", 2),
            ("HUF", 2),
            ("RON", 2),
            ("CHF", 2),
            ("SEK", 2),
            ("NOK", 2),
            ("DKK", 2),
            ("UAH", 2),
            ("RSD", 2),
            ("BAM", 2),
            ("TRY", 2),
            ("AUD", 2),
            ("CAD", 2),
        ];
        for (code, scale) in required {
            let c = Currency::iso(code).unwrap_or_else(|| panic!("{code} nie v ISO registri"));
            assert_eq!(c.scale, scale, "{code}: očakávaná ISO 4217 škála {scale}");
            assert_eq!(c.kind, CurrencyKind::Iso4217);
        }
    }

    #[test]
    fn registry_covers_other_iso_exponents() {
        assert_eq!(iso4217_scale("JPY"), Some(0));
        assert_eq!(iso4217_scale("BHD"), Some(3));
        assert_eq!(iso4217_scale("CLF"), Some(4));
        assert_eq!(iso4217_scale("XXX"), None);
    }

    #[test]
    fn code_is_normalized_and_validated() {
        assert_eq!(Currency::iso("eur").unwrap().code, "EUR");
        assert_eq!(
            Currency::new("EU1", 2, CurrencyKind::Iso4217),
            Err(CurrencyError::InvalidCode("EU1".into()))
        );
        assert_eq!(
            Currency::new("", 2, CurrencyKind::Iso4217),
            Err(CurrencyError::EmptyCode)
        );
        assert!(Currency::new("EU", 2, CurrencyKind::Iso4217).is_err());
        assert!(Currency::new("BITCOIN", 8, CurrencyKind::Custom).is_ok()); // 7 písmen, v rozsahu
        assert!(Currency::new("MONEYTOKEN", 8, CurrencyKind::Custom).is_err()); // > 8 písmen
        assert!(Currency::new("DOGE", 4, CurrencyKind::Custom).is_ok());
    }

    #[test]
    fn is_same_requires_code_scale_and_kind() {
        let a = Currency::iso("EUR").unwrap();
        let b = Currency::iso("EUR").unwrap();
        let c = Currency::custom("EUR", 2).unwrap(); // rovnaký kód, iný druh
        assert!(a.is_same(&b));
        assert!(!a.is_same(&c));
    }
}
