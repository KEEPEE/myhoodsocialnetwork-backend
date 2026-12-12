//! **WI 332 (D-37, D-35):** jedna funkcia pre text sumy — exporty **aj
//! klientské vety** volajú to isté `format_amount_i64` (WI 225). Pôvodne
//! definovaný v `finance_csv_export`; exporty (CSV/OFX/QIF/XML/faktúry) ho
//! už volali, ale klientské error vety pracovali s raw minor jednotkami bez
//! formattera a bez meny — to WI 332 opravuje. Premiestnenie, nie kópia:
//! D-37 (jedna pravda na jednom mieste).
//!
//! Rozhodnutie **bez grupovania tisícov** zdedia sa z CSV rezu (WI 225):
//! export grupy nepoužíva a import akceptuje grupy len po trojiciach
//! číslic, negrupovaný výstup je vždy znovu čitateľný.

/// Minor units na text podľa mierky a desatinného znaku, **bez grupovania**
/// (rozhodnutie v hlavičke a v WI 225). Funkcia je všeobecná — vracia aj
/// záporné hodnoty a hodnoty pod hranicou mierky — export z nej berie kladnú
/// absolútnu hodnotu a smer píše do stĺpca `Typ`.
///
/// Aritmetika je len reťazcová (posun desatinnej čiarky o `scale` cifier
/// zprava), preto žiadne násobenie mocninou desiatich a žiadne pretečenie:
/// `i64::MIN` má absolútnu hodnotu mimo i64, a preto pracujeme s i128
/// magnitúdou. Vždy **bez f64** (D-35).
pub fn format_amount_i64(value: i64, decimal_sep: char, scale: usize) -> String {
    let digits = (value as i128).abs().to_string();
    let mut out = String::new();
    if value < 0 {
        out.push('-');
    }
    if scale == 0 {
        out.push_str(&digits);
    } else if digits.len() <= scale {
        out.push('0');
        out.push(decimal_sep);
        out.push_str(&"0".repeat(scale - digits.len()));
        out.push_str(&digits);
    } else {
        let split = digits.len() - scale;
        out.push_str(&digits[..split]);
        out.push(decimal_sep);
        out.push_str(&digits[split..]);
    }
    out
}

/// **WI 332:** klientské znenie sumy — desatinná čiarka a miena, ak je
/// známa (`12,50 EUR`). Je to len kompozícia nad `format_amount_i64`
/// (D-37: nevynachádzať druhý formatter), nie samostatná aritmetika.
/// `currency: None` znamená, že lokalita menu nepozná (chyba skôr, než sa
/// účet načítal) — veta vtedy menu **nevymýšľa**, ukáže len sumu.
pub fn format_amount_client(value: i64, scale: usize, currency: Option<&str>) -> String {
    let mut text = format_amount_i64(value, ',', scale);
    if let Some(cur) = currency {
        text.push(' ');
        text.push_str(cur);
    }
    text
}

/// **WI 332:** klientské znenie sumy, ktorá **nenie i64** — kanonický
/// desatinný text vstupu, ktorý prerástol i64 (`amount_to_minor` overflow).
/// `format_amount_i64` berie i64, preto takúto hodnotu nemože zformátovať;
/// textová sestra je presná reťazcová transformácia (`.` → `,`, miena ako
/// príloha), nikdy f64 (D-35). Vstup je kanonické desatinné číslo
/// (`-?\d+(\.\d+)?`) — volajúci ho overil parserom pred overflow vetvou.
pub fn format_amount_text(text: &str, currency: Option<&str>) -> String {
    let mut out = text.replace('.', ",");
    if let Some(cur) = currency {
        out.push(' ');
        out.push_str(cur);
    }
    out
}
