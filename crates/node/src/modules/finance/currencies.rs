//! Meny a kurzy — perzistencia, register a REST (F18b rez 2, **WI 136**).
//!
//! Audit WI 53 (verdict (c)): v main bol LEN modelový rez `1c32f64`
//! (čísla bez I/O). Tento rez pridáva chýbajúce štyri veci:
//!
//! 1. **Register ISO 4217** (~155 aktívnych mien: kód, meno, exponent) —
//!    jediný zdroj pravdy je `crates/finance/src/registry.rs`; seed
//!    migrácie V9 je generovaný z toho istého zoznamu a strážny test
//!    `v9_seed_matches_registry_no_drift` (node test
//!    `finance_f18b_currencies.rs`) drží, že sa nemohli rozísť.
//! 2. **Perzistencia** — tabuľky `fin_currency` (meny) a
//!    `fin_rate_history` (historické kurzy ako kanonický TEXT, nikdy
//!    REAL — D-35). Migrácia **V9**: deviatka je voľná a je rezervovaná
//!    na WI 136 pred prvým commitom, lebo poradie verzií sa musí rovnať
//!    poradiu merge (D-62; stráž `d62_finance_ladder_matches_schema_version`).
//! 3. **ECB parser** — `finance::ecb::parse_ecb_reference` (doménový crate,
//!    aditívny; existujúce typy `RateRecord`/`CurrencyPair`/`Date`/
//!    `rate_from_text` neprepísané). Uzol ho volá na `POST
//!    /m/finance/rates/ecb`; doména je autorita pre pravidlá, uzol len
//!    skladá a ukladá (rovnaké rozdelenie ako F18c parita).
//! 4. **REST routes** — `GET /m/finance/currencies`, `GET /m/finance/rates`,
//!    `POST /m/finance/rates/ecb`. Pidané do `ROUTES` aj `REST_RIGHTS`
//!    (stráž `m131_route_table_and_declared_rights_match_exactly`).
//!
//! # Follow-up nity review MR !70 (WI 152)
//! Dve veci, ktoré verdikt určil ako nity (nie blocker) a tento rez uzatvára:
//! 1. **Import je jedna transakcia** — buď všetky riadky, alebo žiadny
//!    (`import_ecb`, vzor `store.rs:1098`); zlyhanie uprostred nesmie
//!    zanechať polovičnú históriu kurzov.
//! 2. **Strop tela pre XML** — `ECB_BODY_LIMIT_BYTES` (256 KiB) viazaný
//!    na namerané veľkosti referenčných súborov ECB, vymáhaný vrstvou
//!    `api::route_body_limit`; prekročenie ide **existujúcim** kódom
//!    `payload_too_large` (WI 95), nie novým.
//!
//! # Prečo globálne tabuľky, nie per-kniha
//! Register ISO 4217 aj ECB referenčné kurzy sú **referenčné údaje** —
//! ISO 4217 je z definície globálne a ECB kurzy sú verejné dáta. Per-kniha
//! by duplikovalo 156 riadkov do každej knihy a znásobilo import. Súkromie
//! kníh to netrpí: tabuľky neobsahujú žiadne používateľské dáta, len
//! kódy/názvy/škály a verejné kurzy. (Projekčný kontrolný súčet kníh ich
//! preto zámernie NEZahŕňa — nie sú súčasťou logu knihy.)
//!
//! # Práva
//! GET cesty sú `Authenticated`: uzol overí reláciu. **Import je admin-only**
//! — verdikt review MR !70 (WI 136): globálne referenčné kurzy píšu do
//! jednej tabuľky `fin_rate_history` shared pre **všetky knihy/tenanty**,
//! takže hociktý prihlásený by otrávil dáta naprieč tenantmi. `import_ecb`
//! volá `require_admin` (finance.rs, pri `caller`) — rovnaký vzor ako
//! uzlové `/admin/*` routes (`api::require_admin`, api.rs:1878): ne-admin
//! → 403 `admin_required`, admin → 200. Import je naďalej **idempotentný
//! upsert verejných referenčných dát** kľúčom `(pair, date, source)`;
//! parser odmietne čokoľvek mimo kanonickej gramatiky, takže vstupom nemožno
//! do tabuľky dostať REAL-štýl ani falošnú menu. (Pôvodná OTVORENÁ PODMIENKA
//! D-100 tým je uzavretá v prospech sprísnenia.)

use super::accounts::is_iso_date;
use super::{caller, db_err, lock, now_secs, require_admin, ApiError, ModuleRouterState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};

/// Migrácia **V9** (WI 136). Číslo je vyššie ako V8 (aditívne stĺpce
/// účtov, F18c/MYHSN-78) a to nie je náhoda: poradie verzií sa musí
/// rovnať poradiu zlúčení (D-62), inak `apply_module_migrations`
/// migráciu ticho preskočí. Aditívna: žiadna existujúca tabuľka sa
/// nemení, len pribúdajú dve nové + seed registra.
///
/// `fin_currency.scale` má CHECK 0..8 — priamo hranica D-35 (vlastné/
/// krypto meny max 8 desatinných miest). Strážny test
/// `scale_constraint_rejects_out_of_range` dokazuje, že bez CHECKu by
/// falošný riadok so škálou 9 prešiel.
///
/// `fin_rate_history.rate` je **TEXT** a kód cesty zapisuje výhradne
/// `finance::rate_to_text` (kanonický tvar). Test
/// `ecb_import_roundtrip_canonical_text` overí `typeof(rate) = 'text'`
/// a presný reťazec — D-35: round-trip strata REAL je presne to, čomu sa
/// vyhnúť.
pub const MIGRATION_V9: &str = "
CREATE TABLE fin_currency (
  code   TEXT NOT NULL PRIMARY KEY,
  name   TEXT NOT NULL,
  scale  INTEGER NOT NULL CHECK (scale BETWEEN 0 AND 8),
  kind   TEXT NOT NULL CHECK (kind IN ('iso', 'custom')),
  active INTEGER NOT NULL DEFAULT 1
) STRICT;

CREATE TABLE fin_rate_history (
  pair       TEXT NOT NULL,
  date       TEXT NOT NULL,
  rate       TEXT NOT NULL,
  source     TEXT NOT NULL DEFAULT 'ecb',
  fetched_at INTEGER NOT NULL,
  PRIMARY KEY (pair, date, source)
) STRICT;
-- Smer dotazu: «kurzy páru v časovom okne» — bez indexu by filter
-- od dátumu bol SCAN cez celú históriu.
CREATE INDEX fin_rate_pair_date ON fin_rate_history (pair, date);

-- Seed registra: generovaný z `crates/finance/src/registry.rs` (155 ISO
-- + BTC). Stráž `v9_seed_matches_registry_no_drift` padne, ak sa register
-- a seed rozídu — duplicácia je takto viazaná na jediný zdroj pravdy.
INSERT INTO fin_currency (code, name, scale, kind) VALUES
    ('AED', 'United Arab Emirates Dirham', 2, 'iso'),
    ('AFN', 'Afghan Afghani', 2, 'iso'),
    ('ALL', 'Albanian Lek', 2, 'iso'),
    ('AMD', 'Armenian Dram', 2, 'iso'),
    ('ANG', 'Netherlands Antillean Guilder', 2, 'iso'),
    ('AOA', 'Angolan Kwanza', 2, 'iso'),
    ('ARS', 'Argentine Peso', 2, 'iso'),
    ('AUD', 'Australian Dollar', 2, 'iso'),
    ('AWG', 'Aruban Florin', 2, 'iso'),
    ('AZN', 'Azerbaijani Manat', 2, 'iso'),
    ('BAM', 'Bosnia-Herzegovina Convertible Mark', 2, 'iso'),
    ('BBD', 'Barbados Dollar', 2, 'iso'),
    ('BDT', 'Bangladeshi Taka', 2, 'iso'),
    ('BGN', 'Bulgarian Lev', 2, 'iso'),
    ('BHD', 'Bahraini Dinar', 3, 'iso'),
    ('BIF', 'Burundi Franc', 0, 'iso'),
    ('BMD', 'Bermudian Dollar', 2, 'iso'),
    ('BND', 'Brunei Darussalam Dollar', 2, 'iso'),
    ('BOB', 'Boliviano', 2, 'iso'),
    ('BRL', 'Brazilian Real', 2, 'iso'),
    ('BSD', 'Bahamian Dollar', 2, 'iso'),
    ('BTN', 'Bhutanese Ngultrum', 2, 'iso'),
    ('BWP', 'Botswana Pula', 2, 'iso'),
    ('BYN', 'Belarusian Ruble', 2, 'iso'),
    ('BZD', 'Belize Dollar', 2, 'iso'),
    ('CAD', 'Canadian Dollar', 2, 'iso'),
    ('CDF', 'Congolese Franc', 2, 'iso'),
    ('CHF', 'Swiss Franc', 2, 'iso'),
    ('CLF', 'Chilean Unidad de Fomento', 4, 'iso'),
    ('CLP', 'Chilean Peso', 0, 'iso'),
    ('CNY', 'Chinese Yuan Renminbi', 2, 'iso'),
    ('COP', 'Colombian Peso', 2, 'iso'),
    ('CRC', 'Costa Rican Colon', 2, 'iso'),
    ('CUP', 'Cuban Peso', 2, 'iso'),
    ('CVE', 'Cape Verde Escudo', 2, 'iso'),
    ('CZK', 'Czech Koruna', 2, 'iso'),
    ('DJF', 'Djibouti Franc', 0, 'iso'),
    ('DKK', 'Danish Krone', 2, 'iso'),
    ('DOP', 'Dominican Peso', 2, 'iso'),
    ('DZD', 'Algerian Dinar', 2, 'iso'),
    ('EGP', 'Egyptian Pound', 2, 'iso'),
    ('ERN', 'Eritrean Nakfa', 2, 'iso'),
    ('ETB', 'Ethiopian Birr', 2, 'iso'),
    ('EUR', 'Euro', 2, 'iso'),
    ('FJD', 'Fiji Dollar', 2, 'iso'),
    ('FKP', 'Falkland Islands Pound', 2, 'iso'),
    ('GBP', 'Pound Sterling', 2, 'iso'),
    ('GEL', 'Georgian Lari', 2, 'iso'),
    ('GHS', 'Ghana Cedi', 2, 'iso'),
    ('GIP', 'Gibraltar Pound', 2, 'iso'),
    ('GMD', 'Gambian Dalasi', 2, 'iso'),
    ('GNF', 'Guinean Franc', 0, 'iso'),
    ('GTQ', 'Guatemalan Quetzal', 2, 'iso'),
    ('GYD', 'Guyana Dollar', 2, 'iso'),
    ('HKD', 'Hong Kong Dollar', 2, 'iso'),
    ('HNL', 'Honduran Lempira', 2, 'iso'),
    ('HTG', 'Haitian Gourde', 2, 'iso'),
    ('HUF', 'Hungarian Forint', 2, 'iso'),
    ('IDR', 'Indonesian Rupiah', 2, 'iso'),
    ('ILS', 'Israeli New Sheqel', 2, 'iso'),
    ('INR', 'Indian Rupee', 2, 'iso'),
    ('IQD', 'Iraqi Dinar', 3, 'iso'),
    ('IRR', 'Iranian Rial', 2, 'iso'),
    ('ISK', 'Icelandic Krona', 0, 'iso'),
    ('JMD', 'Jamaican Dollar', 2, 'iso'),
    ('JOD', 'Jordanian Dinar', 3, 'iso'),
    ('JPY', 'Japanese Yen', 0, 'iso'),
    ('KES', 'Kenyan Shilling', 2, 'iso'),
    ('KGS', 'Kyrgyzstani Som', 2, 'iso'),
    ('KHR', 'Cambodian Riel', 2, 'iso'),
    ('KMF', 'Comoro Franc', 0, 'iso'),
    ('KPW', 'North Korean Won', 2, 'iso'),
    ('KRW', 'South Korean Won', 0, 'iso'),
    ('KWD', 'Kuwaiti Dinar', 3, 'iso'),
    ('KYD', 'Cayman Islands Dollar', 2, 'iso'),
    ('KZT', 'Kazakhstani Tenge', 2, 'iso'),
    ('LAK', 'Lao Kip', 2, 'iso'),
    ('LBP', 'Lebanese Pound', 2, 'iso'),
    ('LKR', 'Sri Lanka Rupee', 2, 'iso'),
    ('LRD', 'Liberian Dollar', 2, 'iso'),
    ('LSL', 'Lesotho Loti', 2, 'iso'),
    ('LYD', 'Libyan Dinar', 3, 'iso'),
    ('MAD', 'Moroccan Dirham', 2, 'iso'),
    ('MDL', 'Moldovan Leu', 2, 'iso'),
    ('MGA', 'Malagasy Ariary', 2, 'iso'),
    ('MKD', 'Macedonian Denar', 2, 'iso'),
    ('MMK', 'Myanmar Kyat', 2, 'iso'),
    ('MNT', 'Mongolian Tugrik', 2, 'iso'),
    ('MOP', 'Macao Pataca', 2, 'iso'),
    ('MRU', 'Mauritanian Ouguiya', 2, 'iso'),
    ('MUR', 'Mauritian Rupee', 2, 'iso'),
    ('MVR', 'Maldivian Rufiyaa', 2, 'iso'),
    ('MWK', 'Malawi Kwacha', 2, 'iso'),
    ('MXN', 'Mexican Peso', 2, 'iso'),
    ('MYR', 'Malaysian Ringgit', 2, 'iso'),
    ('MZN', 'Mozambique Metical', 2, 'iso'),
    ('NAD', 'Namibia Dollar', 2, 'iso'),
    ('NGN', 'Nigerian Naira', 2, 'iso'),
    ('NIO', 'Nicaraguan Cordoba Oro', 2, 'iso'),
    ('NOK', 'Norwegian Krone', 2, 'iso'),
    ('NPR', 'Nepalese Rupee', 2, 'iso'),
    ('NZD', 'New Zealand Dollar', 2, 'iso'),
    ('OMR', 'Rial Omani', 3, 'iso'),
    ('PAB', 'Panamanian Balboa', 2, 'iso'),
    ('PEN', 'Peruvian Sol', 2, 'iso'),
    ('PGK', 'Papua New Guinea Kina', 2, 'iso'),
    ('PHP', 'Philippine Peso', 2, 'iso'),
    ('PKR', 'Pakistan Rupee', 2, 'iso'),
    ('PLN', 'Polish Zloty', 2, 'iso'),
    ('PYG', 'Paraguayan Guarani', 0, 'iso'),
    ('QAR', 'Qatari Rial', 2, 'iso'),
    ('RON', 'Romanian Leu', 2, 'iso'),
    ('RSD', 'Serbian Dinar', 2, 'iso'),
    ('RUB', 'Russian Ruble', 2, 'iso'),
    ('RWF', 'Rwandan Franc', 0, 'iso'),
    ('SAR', 'Saudi Riyal', 2, 'iso'),
    ('SBD', 'Solomon Islands Dollar', 2, 'iso'),
    ('SCR', 'Seychelles Rupee', 2, 'iso'),
    ('SDG', 'Sudanese Pound', 2, 'iso'),
    ('SEK', 'Swedish Krona', 2, 'iso'),
    ('SGD', 'Singapore Dollar', 2, 'iso'),
    ('SHP', 'Saint Helena Pound', 2, 'iso'),
    ('SLE', 'Sierra Leone Leone', 2, 'iso'),
    ('SOS', 'Somali Shilling', 2, 'iso'),
    ('SRD', 'Surinam Dollar', 2, 'iso'),
    ('SSP', 'South Sudanese Pound', 2, 'iso'),
    ('STN', 'Sao Tome and Principe Dobra', 2, 'iso'),
    ('SYP', 'Syrian Pound', 2, 'iso'),
    ('SZL', 'Eswatini Lilangeni', 2, 'iso'),
    ('THB', 'Thai Baht', 2, 'iso'),
    ('TJS', 'Tajikistani Somoni', 2, 'iso'),
    ('TMT', 'Turkmenistan New Manat', 2, 'iso'),
    ('TND', 'Tunisian Dinar', 3, 'iso'),
    ('TOP', 'Tongan Pa''anga', 2, 'iso'),
    ('TRY', 'Turkish Lira', 2, 'iso'),
    ('TTD', 'Trinidad and Tobago Dollar', 2, 'iso'),
    ('TWD', 'New Taiwan Dollar', 2, 'iso'),
    ('TZS', 'Tanzanian Shilling', 2, 'iso'),
    ('UAH', 'Ukrainian Hryvnia', 2, 'iso'),
    ('UGX', 'Ugandan Shilling', 0, 'iso'),
    ('USD', 'United States Dollar', 2, 'iso'),
    ('UYU', 'Uruguayan Peso', 2, 'iso'),
    ('UZS', 'Uzbekistan Som', 2, 'iso'),
    ('VES', 'Venezuelan Bolivar Soberano', 2, 'iso'),
    ('VND', 'Vietnamese Dong', 2, 'iso'),
    ('VUV', 'Vanuatu Vatu', 0, 'iso'),
    ('WST', 'Samoan Tala', 2, 'iso'),
    ('XAF', 'CFA Franc BEAC', 0, 'iso'),
    ('XCD', 'East Caribbean Dollar', 2, 'iso'),
    ('XOF', 'CFA Franc BCEAO', 0, 'iso'),
    ('XPF', 'CFP Franc', 0, 'iso'),
    ('YER', 'Yemeni Rial', 2, 'iso'),
    ('ZAR', 'South African Rand', 2, 'iso'),
    ('ZMW', 'Zambian Kwacha', 2, 'iso'),
    ('ZWG', 'Zimbabwe ZiG', 2, 'iso'),
    ('BTC', 'Bitcoin', 8, 'custom');
";

/// `GET /m/finance/currencies` — výpis perzistovaného registra.
///
/// Kľúčové stránkovanie po `code` (žiadny OFFSET — rovnaká disciplína
/// ako pri účtoch/štítkoch). `kind=iso|custom` a `search` (kód alebo
/// meno) sú filtre karty „zoznam mien“.
#[derive(Deserialize)]
pub struct CurrencyQuery {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub after_code: Option<String>,
}

pub async fn list_currencies(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Query(q): Query<CurrencyQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let _who = caller(&store, &headers)?;
    let kind = match q.kind.as_deref() {
        None | Some("") => None,
        Some(k @ ("iso" | "custom")) => Some(k),
        Some(other) => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("`kind` musi byt 'iso' alebo 'custom', dostane {other:?}"),
                "invalid_kind",
            ))
        }
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let after_code = q.after_code.unwrap_or_default().to_ascii_uppercase();
    let search = q.search.unwrap_or_default().to_ascii_uppercase();
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT code, name, scale, kind, active FROM fin_currency \
             WHERE (?1 IS NULL OR kind = ?1) \
               AND code > ?2 \
               AND (?3 = '' OR code LIKE '%' || ?3 || '%' OR upper(name) LIKE '%' || ?3 || '%') \
             ORDER BY code LIMIT ?4",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![kind, after_code, search, limit], |r| {
            Ok(json!({
                "code": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "scale": r.get::<_, i64>(2)?,
                "kind": r.get::<_, String>(3)?,
                "active": r.get::<_, i64>(4)? != 0,
            }))
        })
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    let next_after_code = if items.len() as i64 == limit {
        items
            .last()
            .map(|it| it["code"].clone())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(Json(json!({
        "currencies": items,
        "count": items.len(),
        "next_after_code": next_after_code,
    })))
}

/// `GET /m/finance/rates` — historické kurzy (datumovaná rada, D-35).
///
/// Filtre: `pair` (text tvaru `EUR/USD`), `from`/`to` (ISO dátum,
/// oboje inclusive), `source`. Radiť od najnovšieho dátumu je jediné
/// poradie, ktoré má pre „kurzy v časovom okne“ význam.
#[derive(Deserialize)]
pub struct RateQuery {
    #[serde(default)]
    pub pair: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Text páru: dva kódy 3..=8 veľkých písmen oddelené `/`. (Kódy s
/// diakritikou, prázdne strany, `A/B/C` — to všetko je zamietnutý
/// vstup, nie „nepridáva sa riadok“.)
fn is_pair_text(s: &str) -> bool {
    let mut parts = s.split('/');
    let (a, b, extra) = (parts.next(), parts.next(), parts.next());
    let code_ok = |c: &str| {
        (3..=8).contains(&c.len()) && c.bytes().all(|ch| ch.is_ascii_uppercase())
    };
    match (a, b, extra) {
        (Some(a), Some(b), None) => code_ok(a) && code_ok(b),
        _ => false,
    }
}

pub async fn list_rates(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Query(q): Query<RateQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let _who = caller(&store, &headers)?;
    let pair = q.pair.unwrap_or_default().to_ascii_uppercase();
    if !pair.is_empty() && !is_pair_text(&pair) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "`pair` musi byt tvaru 'EUR/USD' (kody 3..=8 velkych pismen)",
            "invalid_pair",
        ));
    }
    for (key, val) in [("from", &q.from), ("to", &q.to)] {
        if let Some(d) = val {
            if !is_iso_date(d) {
                return Err(ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    format!("`{key}` musi byt ISO datum YYYY-MM-DD"),
                    "invalid_date",
                ));
            }
        }
    }
    let source = q.source.unwrap_or_default().to_ascii_lowercase();
    let from = q.from.unwrap_or_default();
    let to = q.to.unwrap_or_default();
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let mut stmt = store
        .read_conn()
        .prepare(
            "SELECT pair, date, rate, source FROM fin_rate_history \
             WHERE (?1 = '' OR pair = ?1) \
               AND (?2 = '' OR date >= ?2) \
               AND (?3 = '' OR date <= ?3) \
               AND (?4 = '' OR source = ?4) \
             ORDER BY date DESC, pair ASC LIMIT ?5",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![pair, from, to, source, limit], |r| {
            Ok(json!({
                "pair": r.get::<_, String>(0)?,
                "date": r.get::<_, String>(1)?,
                "rate": r.get::<_, String>(2)?,
                "source": r.get::<_, String>(3)?,
            }))
        })
        .map_err(db_err)?;
    let items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    Ok(Json(json!({ "rates": items, "count": items.len() })))
}

/// **Strop tela** pre `POST /m/finance/rates/ecb` (follow-up nita review
/// MR !70, WI 152): parser do tohto rezu prijímal telo bez vlastného
/// stropu — jediná obrana bol globálny strop `api::GLOBAL_BODY_LIMIT_BYTES`
/// (2 MiB, api.rs:344), ktorý nie je viazaný na veľkosť ECB referenčných
/// súborov.
///
/// **Zmerané 2026-11-24 priamo z `www.ecb.europa.eu/stats/eurofxref/`:**
/// `eurofxref-daily.xml` = **1 547 B**, `eurofxref-hist-90days.xml` =
/// **97 747 B**, `eurofxref-hist.xml` (celá história) = **8 231 440 B**.
/// Strop 256 KiB = 262 144 B je **170×** daily súbor a **2,7×** 90-dňová
/// história — realistický backfill payload prejde s rezervou. Celá história
/// (7,85 MiB) nešla cez REST ani pred týmto rezom: globálny strop 2 MiB ju
/// odmietol na limitnej vrstve. **Sprísnenie oproti minulé:** telá medzi
/// 256 KiB a 2 MiB (časti hist súboru), ktoré doteraz prešli globálnym
/// stropom, teraz dostanú 413 — route je **nová z !70** (merge 2026-11-24
/// 17:51), neexistuje o ňu žiadny nasadený konzument, a 413 ide existujúcim
/// kódom `payload_too_large` (api.rs:286, WI 95), nie novým.
///
/// Vymáhané vrstvou [`crate::api::route_body_limit`] na routy (vzor
/// `finance_backup.rs:599-604`), nie v handleri — 413 tak padne skôr, než
/// handler vôbec začne, a obálka hlási `limit_bytes` tohto stropu.
pub const ECB_BODY_LIMIT_BYTES: usize = 256 * 1024;

/// `POST /m/finance/rates/ecb` — import ECB referenčných kurzov.
///
/// Telo je surový XML súbor ECB (`eurofxref-daily.xml` alebo
/// `eurofxref-hist.xml`), nad stropom [`ECB_BODY_LIMIT_BYTES`] = 413
/// `payload_too_large` (limitná vrstva, nie handler). Parser je
/// **doménový** (`finance::ecb`): zamietne nekanonický kurz, neznámy kód,
/// dátum mimo `YYYY-MM-DD` a zápornú/nulovú hodnotu — teda čokoľvek, čo by
/// do histórie vnieslo REAL-štýl alebo falošnú menu. Ukladá sa
/// `rate_to_text` (kanonický TEXT). Upsert kľúčom `(pair, date, source)`
/// je idempotentný: rovnaký súbor dvakrát neznamená dva záznamy.
///
/// **Atomický import** (follow-up nita review MR !70, WI 152): všetky
/// riadky sa píšu v **jednej transakcii** — zlyhanie uprostred (SQLITE_BUSY,
/// I/O chyba, trigger) nesmie zanechať polovičnú históriu. Test
/// `ecb_import_atomic_rolls_back_all_rows_on_mid_failure` dokazuje oboje:
/// s transakciou nezostane žiadny riadok, bez nej by prvá trojica riadkov
/// zostala commitnutá.
///
/// **Admin-only** (review MR !70): kurzy sú globálne pre všetky knihy,
/// ne-admin člen dostane 403 `admin_required` (rovnaký kód ako `/admin/*`).
pub async fn import_ecb(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let mut store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_admin(&who)?;
    let xml = std::str::from_utf8(&body).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "telo musi byt UTF-8 XML (ECB eurofxref)",
            "invalid_body",
        )
    })?;
    let records = finance_dom::parse_ecb_reference(xml).map_err(|e| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            format!("ECB parser: {e}"),
            "ecb_parse_failed",
        )
    })?;
    let now = now_secs() as i64;
    let (mut inserted, mut updated) = (0i64, 0i64);
    {
        let conn = store.module_conn();
        // WI 152 (nita review !70): **buď všetky riadky, alebo žiadny.**
        // `unchecked_transaction` je vzor, akým uzol uzatvára viac zápisov
        // už inde (`store.rs:1098` `create_channel`: `let tx =
        // self.conn.unchecked_transaction()?; ... tx.commit()?;`; celá
        // migračná sekvencia `store.rs:957`). Bez tx beží každý `execute`
        // v autocommite — zlyhanie na N-tom riadku by zanechalo N-1
        // commitnutých riadkov, teda polovičnú históriu kurzov. `tx` sa
        // pri `?` zahodí bez `commit()` a Drop z neho urobí ROLLBACK.
        let tx = conn.unchecked_transaction().map_err(db_err)?;
        for rec in &records {
            let pair = rec.pair.to_text();
            let date = rec.date.to_iso();
            let rate = finance_dom::rate_to_text(rec.rate);
            let seen: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM fin_rate_history \
                     WHERE pair = ?1 AND date = ?2 AND source = 'ecb'",
                    params![pair, date],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            tx.execute(
                "INSERT INTO fin_rate_history (pair, date, rate, source, fetched_at) \
                 VALUES (?1, ?2, ?3, 'ecb', ?4) \
                 ON CONFLICT(pair, date, source) \
                 DO UPDATE SET rate = excluded.rate, fetched_at = excluded.fetched_at",
                params![pair, date, rate, now],
            )
            .map_err(db_err)?;
            if seen > 0 {
                updated += 1;
            } else {
                inserted += 1;
            }
        }
        tx.commit().map_err(db_err)?;
    }
    Ok(Json(json!({
        "inserted": inserted,
        "updated": updated,
        "records": records.len(),
    })))
}
