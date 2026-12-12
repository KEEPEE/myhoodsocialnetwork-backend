//! REST cesty pre účty a transakcie — F18c rez B (MYHSN-78).
//!
//! # Prečo REST vôbec, keď existuje WS
//! Klient neposiela `fin.op` po WS priamo pre bežnú prácu — posielá ich cez
//! REST, uzol ich zabalí a podpíše ako záznam kanála. WS je prenosová vrstva
//! logu, REST je pracovné rozhranie. Preto tu platí to isté, čo pri F18a:
//! **validácia je jedna a tá istá** pre obe cesty (D-37) — tvar rieši
//! `validate_shape` v `parse_op`, stav a rola rieši `gate`, a matica rolí je
//! `role_allows`. Keby REST mal vlastnú kontrolu, WS a REST by sa rozšli.
//!
//! # Prečo append a aplikácia v jednej transakcii
//! `submit` vloží záznam **a** aplikuje operáciu v tej istej SQLite
//! transakcii. Ak kontrola alebo aplikácia zlyhá, transakcia sa vráti a v
//! logu nezostane zamietnutý záznam — to je D-37 (odmietnutie nesmie nechať
//! dieru v poradí) a zároveň D-35 (projekcia je vždy presne aplikovaný log).
//!
//! # Stránkovanie
//! Karta vyžaduje **row-value keyset** `(date, tx_id) < (?,?)`, nie OFFSET
//! (merané 10,9 ms verzus 40,4 ms). Používame to isté péro ako F18a pri
//! zozname kníh: podmienka `(?p = '' OR (a,b) < (?p,?q))`, teda prvá
//! stránka nemá žiadny kurzor a ďalšie naväzujú na posledný riadok.
//!
//! # Zostatok sa nikde neukladá
//! `balance` je vždy vypočítaný z `fin_transaction` (D-35: klient nikdy
//! nezapisuje zostatky). Preto je samostatná čítacia cesta a voliteľný
//! príznak pri zozname účtov.

// **WI 327 druhá časť (D-37):** tá istá klientská veta ako v `api` — jedna
// konštanta pre `account_not_found` naprieč WS aj REST. `api.rs` nie je
// feature-gated, gated modul z neho importovať môže.
use crate::api::MSG_ACCOUNT_NOT_FOUND;
use super::accounts;
use super::error_envelope;
use super::fields;
use super::payee_rules;
use super::payees;
use super::rest_tags;
use super::tags;
use super::{
    apply_op, book_channel_id, caller, db_err, lock, now_secs, parse_op, sql_err, to_hex, uuid_v4,
    ApiError, Caller, ModuleRouterState, Payload, Store, StoreError,
};
use axum::extract::{FromRequest, Path, Query, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::params;
use serde::de::{DeserializeOwned, Deserializer};
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// MYHSN-78: `Option<Value>` má pre serde z `null` hodnotu `None`, a to je
/// nezlučiteľné so žiadosťou „pole prišlo a **má sa vymazať**“. Tento
/// deserializér deserializuje hodnotu priamo ako `Value` (JSON `null` je
/// `Value::Null`, nie `None`); chýbajúce pole cez `#[serde(default)]`
/// zostáva skutočné `None`. Pokus použiť `deserialize_option` by padol na
/// rovnakom mieste — serde_json volá `visit_none` presne na `null`, teda
/// rozdiel medzi „neprišlo“ a „vymaž“ by zmizol. Bez tohto by klient nemohol
/// vymazať ikonu ani číslo inak ako prázdny reťazec a `null` by bol tiché
/// nič — presne tá lživosť, ktorú D-64 zakazuje.
fn keep_null<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

// --- telá dopytov ----------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct NewAccount {
    pub name: String,
    #[serde(rename = "type")]
    pub acct_type: String,
    pub currency: String,
    #[serde(default)]
    pub currency_scale: Option<i64>,
    #[serde(default)]
    pub initial_balance: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub credit_limit: Option<String>,
    #[serde(default)]
    pub position: Option<i64>,
    // MYHSN-78: aditívne metadata účtu. `favorite` je na drôte boolean
    // (D-68 zakazuje JSON číslo len pre **peniaze**). Textové polia sú
    // `Option<String>`: neprítomné = nevkladá sa, prázdny reťazec = NULL.
    #[serde(default)]
    pub favorite: Option<bool>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub account_number: Option<String>,
    #[serde(default)]
    pub initial_date: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AccountUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub credit_limit: Option<Value>,
    /// D-71: premenované je **len lokálne Rust meno**. `lock_from` zostáva
    /// kľúčom na drôte (štruktúra derivuje `Deserialize` bez menového rename,
    /// takže meno poľa bolo kontrakt) aj názvom stĺpca v perzistencii —
    /// `rename` drží obe nedotknuté. Bez neho by premenovanie ticho zmenilo
    /// API, čo D-71 zakazuje.
    #[serde(default, rename = "lock_from")]
    pub lock_date: Option<Value>,
    #[serde(default)]
    pub closed_on: Option<Value>,
    #[serde(default)]
    pub parent_id: Option<Value>,
    #[serde(default)]
    pub position: Option<i64>,
    // MYHSN-78: aditívne metadata. `Option<Value>` (nie `Option<String>`)
    // ako pri `credit_limit` — klient posiela aj `null`. Rozdiel oproti
    // `credit_limit`: tu **null aj prázdny reťazec skutočne vymažú**
    // (`keep_null` odlíši null od neprítomného poľa, handler z null
    // urobí prázdny reťazec a aplikácia z neho NULL). Pri `credit_limit` to
    // takto nastavené nebolo a meniť ho tu nemôžem — to by bola zmena
    // existujúceho správania, nie adícia.
    #[serde(default)]
    pub favorite: Option<Value>,
    #[serde(default, deserialize_with = "keep_null")]
    pub icon: Option<Value>,
    #[serde(default, deserialize_with = "keep_null")]
    pub account_number: Option<Value>,
    #[serde(default, deserialize_with = "keep_null")]
    pub initial_date: Option<Value>,
    /// Optimistická konkurencia: klient pošle verziu, ktorú videl. Bez nej
    /// rozhoduje posledné zápis — to je pri peniazoch tichá strata dát.
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// Telo `POST /m/finance/books/{b}/transactions`.
///
/// **WI 149 (D-64):** `deny_unknown_fields` nie je dekorácia. Pred ním
/// serde neznámy kľúč **ticho zahodil** a uzol odpovedal 201 — zmerané
/// pred zmenou: `{"amount":"10.00","amounte":"99.00"}` vytvoril transakciu
/// so sumou 10.00 bez jediného varovania. Kľúč, ktorý tvar nepripúšťa, je
/// chyba dopytu a musí sa vrátiť späť (kód `unknown_field` — pozri
/// `CodedJson`).
///
/// `tx_id` tu **nie je** a ani ním nebude: id transakcie generuje uzol
/// (`uuid_v4()` v `create_txn`), klientovi ho vráti `ack.tx_id`. Na WS je
/// `tx_id` platný kľúč `data` (WS klient si id nesie sám), na RESTe bol
/// doteraz tichým no-opom — od WI 149 je to hlasné 422 `unknown_field`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTxn {
    pub account_id: String,
    pub date: String,
    /// F18d (MYHSN-79) / D-68: suma je **reťazec** hlavnej jednotky, nikdy
    /// JSON číslo. `amount_to_minor` ju prevedie presne; validátor D-75 (M3)
    /// sprísní tvar na presne `currency_scale` desatinných miest.
    pub amount: String,
    #[serde(default)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub payee_id: Option<String>,
    /// **WI 265 (F20.3):** väzba na projekt/nákladové stredisko. Tvar
    /// (UUID) a existencia (živý projekt v knihe) stráži `validate_shape`
    /// a `gate` — DTO je len priechod (D-37).
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// **F18i rez 1 (WI 60):** follow-up údaj položky (doc 1018 §2.4,
    /// MMEX „followup id“) — krátky text alebo dátum, max 64 znakov.
    /// Tvar stráže `validate_shape` (`check_meta_text`), nie DTO (D-37:
    /// jedna validácia pre WS aj REST).
    #[serde(default)]
    pub followup: Option<String>,
    /// F18d rez 2: riadky rozdelenia. REST sem **nedáva vlastný validátor** —
    /// tvar rieši `validate_splits_shape` v `parse_op` (D-37: jedna validácia
    /// pre WS aj REST) a súčet uzatvára `gate`. `Value` je zámerne: keby REST
    /// deserializoval riadky do štruktúry, vznikla by druhá definícia tvaru
    /// — presne chyba, ktorú D-37 zakazuje.
    #[serde(default)]
    pub splits: Option<Value>,
}

/// **WI 90 (cross-book prevod):** telo `POST /m/finance/books/{b}/transfers`.
/// `b` je **zdrojová** kniha, cieľová kniha žije v tele (`to_book_id`).
/// `deny_unknown_fields` je súčasť karty: audit ukázal, že neznáme kľúče sa
/// pri `txn_create` ticho ignorujú — nová cesta ich nesmie zopakovať ani na
/// úrovni HTTP tela (na úrovni `data` ich odmieta `validate_shape`, D-37).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTransfer {
    /// účet zdrojovej knihy, z ktorého peniaze vychádzajú
    pub account_id: String,
    /// cieľová kniha — autor v nej potrebuje rolu oprávňujúcu zápis
    pub to_book_id: String,
    /// účet cieľovej knihy, do ktorého peniaze vstupujú
    pub to_account_id: String,
    pub date: String,
    /// D-68: suma je reťazec hlavnej jednotky, nikdy JSON číslo
    pub amount: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// **WI 90 F18 FX (rez 1):** kurz prevodu. Povinný, keď sa meny oboch
    /// účtov líšia; zakázaný, keď sú rovnaké. Uzol si kurz **nikdy**
    /// neodvodzuje z predvolenia ani si ho neprečíta z `fin_rate_history` —
    /// to, čo sa zapíše do kníh, musí byť to, čo klient tvrdí (D-35/D-64).
    /// Kanonický desatinný text, nikdy JSON číslo (D-68).
    #[serde(default)]
    pub fx_rate: Option<String>,
    /// Smer kurzu ako pár `ZDROJ/CIEĽ` (napr. `EUR/CZK`). Povinný spolu
    /// s `fx_rate`: samotné číslo nehovorí, ktorým smerom sa násobí, a
    /// prehodený smer je tichá stonásobná chyba.
    #[serde(default)]
    pub fx_pair: Option<String>,
}

/// Telo `PUT /m/finance/books/{b}/transactions/{t}`.
///
/// **WI 149 (D-64):** `deny_unknown_fields` — preklep v kľúči pri zmene
/// dnes znamená „pole sa netýka“ a klient si odnesie 200 s presvedčením,
/// že niečo zmenil. Odteraz je to 422 `unknown_field`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TxnUpdate {
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub amount: Option<String>,
    /// **WI 124:** `double_option`, nie plain `Option<Value>`. Plain
    /// `Option` zlije „pole chýba" a „pole = `null`" do jedného `None`, a
    /// handler by potom klientovi, kto pošle `{"payee_id": null}`, vrátil
    /// 200 so **zachovanou** hodnotou — tichá lživosť, ktorú D-64 zakazuje.
    /// Tu je `None` = absencia (nemeniť), `Some(Value::Null)` = vymazať.
    #[serde(default, deserialize_with = "present_or_null")]
    pub category_id: Option<Value>,
    #[serde(default, deserialize_with = "present_or_null")]
    pub payee_id: Option<Value>,
    /// **WI 265 (F20.3):** väzba na projekt — `present_or_null` ako
    /// `payee_id` (WI 124): absencia = nemeniť, `null` = vymazať.
    #[serde(default, deserialize_with = "present_or_null")]
    pub project_id: Option<Value>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// **F18i rez 1 (WI 60):** follow-up údaj. `present_or_null`, nie plain
    /// `Option<String>` — rovnaký dôvod ako pri `payee_id` (WI 124): plain
    /// `Option` zlije „pole chýba“ a „pole = `null`“ do jedného `None` a
    /// klient, kto pošle `{"followup": null}`, by dostal 200 so **zachovanou**
    /// hodnotou. To je tichá lživosť, ktorú D-64 zakazuje (absencia = nemeniť,
    /// `null` = vymazať). Handler pole len prenesie; `validate_shape` a
    /// `apply_txn_update` už tri stavy rozlišujú.
    #[serde(default, deserialize_with = "present_or_null")]
    pub followup: Option<Value>,
    #[serde(default)]
    pub expected_version: Option<i64>,
    /// F18d rez 2: `splits` prítomný = nahradenie riadkov, `splits: []` =
    /// zrušenie rozdelenia, pole chýba = splitov sa netýka. Rozlíšenie
    /// prítomnosť-vs-hodnota je rovnaké ako pri `trashed_on` (F18c).
    #[serde(default)]
    pub splits: Option<Value>,
    /// **WI 149 — prečo je toto pole v DTO, ktoré účet nepresúva:**
    /// `deny_unknown_fields` by inak z `account_id` urobil neznámy kľúč a
    /// odpoveď by bola všeobecné `unknown_field`. To by bolo **slabšie**
    /// ako dnešok: `validate_shape` má na tento príklad menované
    /// odmietnutie `account_immutable` (transakciu nemožno presunúť medzi
    /// účtami — iný rez) a klient podľa neho vie, čo má urobiť. Pole tu
    /// preto **len prejde parsovaním**; handler ho vloží do `data` a
    /// `validate_shape` ho odmietne ako `account_immutable` **skôr**, než
    /// príde na `reject_unknown_keys`. Nikto ho pri zápise nečíta.
    #[serde(default)]
    pub account_id: Option<Value>,
}

/// **F18i rez 2 (WI 60):** telo `POST /m/finance/books/{b}/transactions/reconcile`
/// — hromadné odsúhlasenie výpisu (doc 1018 §2.9 „Odsúhlasiť“ / „Odsúhlasiť
/// neskôr“). `deny_unknown_fields` nie je dekorácia (WI 149, D-64): preklep v
/// kľúči by inak znamenal, že uzol odpovie 200 a klient si odnesie
/// presvedčenie, že odsúhlasenie prebehlo — pritom sa nestalo nič.
///
/// `expected_version` tu **nie je** a vedome ho nedokresľujeme: model ho nemá
/// a handler posiela do obálky `None` (pozri `reconcile_txn` — otvorená
/// otázka riaditeľovi, deklarovaná v MR). D-74: parameter, kto sa nečíta, by
/// tvrdil, že operácia kontroluje verziu, čo nekontroluje.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileTxns {
    /// položky, ktoré sa majú odsúhlasiť. Tvar (UUID, duplicity, strop 500)
    /// stráž `validate_shape` → `reconcile_ids` v `accounts.rs`, **nie DTO**:
    /// D-37 zakazuje druhú definíciu tvaru na RESTe.
    pub tx_ids: Vec<String>,
    /// cieľový stav: `reconciled` | `followup` | `unreconciled`
    /// (`RECONCILE_STATUSES`). `void` sem nepatrí — zrušenie je iný úmysel a
    /// patrí na `txn_update` (test `f18i_reconcile_odmieta_void_…`, rez 1).
    pub status: String,
}

/// **WI 149:** JSON telo, ktoré nespĺňa DTO, musí mať strojový kód.
///
/// Prečo to existuje — zmerané pred zmenou na ceste, ktorá už
/// `deny_unknown_fields` má (`POST …/transfers` s kľúčom `amounte`): axum
/// 0.8 odpovie **422** s `content-type: text/plain; charset=utf-8` a telom
/// presne
/// `Failed to deserialize the JSON body into the target type: amounte: unknown field \`amounte\`, expected one of \`account_id\`, … at line 1 column 79`
/// — **plain text, bez kľúča `code`**. Klient sa rozhoduje podľa strojového
/// kódu (D-68/D-75), nie podľa prekladateľného textu, a fixtúra D-69
/// vyžaduje `error_code`. Tento extraktor preto obalí axumovo odmietnutie
/// do našej obálky `{"error","code"}` s kódom `unknown_field`.
///
/// Status berieme od axumu (`rej.status()`, teda 422). **Text už nie:** do
/// poľa `error` ide slovenská veta z `accounts::unknown_field_veta`, tá
/// istá, čo na modulovej ceste (WI 330, D-37 — jedna veta, dvaja producenti).
/// Surová serde veta menujúca kľúč ide do logu, lebo patrí prevádzkovateľovi,
/// nie klientovi (vzor WI 326). Súradnica `at line 1 column 79` prezrádza
/// vnútornú štruktúru tela a klientovi nehovorí nič — neposiela sa vôbec.
/// **Ostatné odmietnutia** (syntaktická chyba JSON, chýbajúce povinné
/// pole, zlý typ hodnoty) idú naďalej cez axumu nezmenené: táto vrstva
/// im nerozkazuje a nemaže z nich ani status, ani text.
#[derive(Debug)]
pub struct CodedJson<T>(pub T);

impl<T, S> FromRequest<S> for CodedJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(CodedJson(value)),
            Err(rej) => {
                let text = rej.body_text();
                if text.contains("unknown field") {
                    let status = rej.status();
                    let veta = match rozloz_unknown_field(&text) {
                        Some((kluc, povolene)) => {
                            accounts::unknown_field_veta(kluc, &povolene)
                        }
                        // Nerozumieme texte (zmení ho závislosť). Surovú vetu
                        // klientovi nedáme — to zakazuje WI 330 — a radšej
                        // povieme menej po slovensky než viac v angličtine.
                        None => accounts::UNKNOWN_FIELD_VETA_VSEOBECNA.to_string(),
                    };
                    tracing::warn!(
                        serde_odmietnutie = %text,
                        rozlozene = veta != accounts::UNKNOWN_FIELD_VETA_VSEOBECNA,
                        "neznámy kľúč v JSON tele: surová veta patrí do logu"
                    );
                    return Err(ApiError::coded(status, veta, "unknown_field").into_response());
                }
                Err(rej.into_response())
            }
        }
    }
}

/// **WI 330:** vyberie z odmietnutia axumu/serde to, čo patrí klientovi —
/// meno zlého kľúča a zoznam povolených — a nič iné.
///
/// Zmerané dva tvary, oba reálne na `origin/main`:
///
/// * `` …: txid: unknown field `txid`, expected `tx_ids` or `status` at line 1 column 79 ``
/// * `` …: amounte: unknown field `amounte`, expected one of `account_id`, `to_book_id`, … at line 1 column 79 ``
///
/// `None` znamená, že textu nerozumieme. Volajúci vtedy **nesmie** pustiť
/// surovú vetu do odpovede (karta to zakazuje) — vráti všeobecnú formuláciu a
/// surový text pośle do logu. Testy, ktoré pinujú menovanie kľúča, potom
/// zčervenejú a povedia nám, že závislosť zmenila slová — čo je presne ten
/// signál, ktorý surová veta klientovi maskovala.
fn rozloz_unknown_field(text: &str) -> Option<(&str, Vec<&str>)> {
    const OZNACENIE: &str = "unknown field `";
    let i = text.find(OZNACENIE)?;
    let za_marker = &text[i + OZNACENIE.len()..];
    let kluc = za_marker.split('`').next().filter(|s| !s.is_empty())?;
    // Zvyšok **za uzavretou uzávierkou kľúča**, nie druhý úsek medzi
    // backtickmi. (Prvá verzia brala druhý úsek a dostala ", expected " —
    // zoznam povolených totiž začína až tretím backtickom, takže druhý úsek
    // je medzera medzi kľúčom a slovom `expected`.) `get` namiesto indexovania:
    // kľúč môže byť ne-ASCII a nebyť na hranici znaku nesmie panicnúť.
    let zvysok = za_marker.get(kluc.len() + 1..)?;
    let zvysok = zvysok.split(" at line ").next().unwrap_or(zvysok);
    let ocakavania = zvysok.split_once("expected ").map(|(_, d)| d)?;
    // `one of` predchádza zoznamu oddelenému čiarkou; bez neho je to `a` or `b`.
    let kusy: Vec<&str> = if let Some(zoznam) = ocakavania.strip_prefix("one of ") {
        zoznam.split(',').collect()
    } else {
        ocakavania.split(" or ").collect()
    };
    let povolene: Vec<&str> = kusy
        .into_iter()
        .map(|s| s.trim().trim_matches('`').trim())
        .filter(|s| !s.is_empty())
        .collect();
    if povolene.is_empty() {
        return None;
    }
    Some((kluc, povolene))
}

/// Deserializátor, ktorý rozlíši tri stavy: pole **chýba** → `None`,
/// pole = `null` → `Some(Value::Null)`, pole = hodnota → `Some(hodnota)`.
///
/// Bez neho to nejde: `Option<T>` v serde znamená „chýba **alebo** null",
/// a presne to bol dôvod, preko prvý rez REST nedokázal **odpojiť**
/// príjemcu — klient poslal `null`, uzol odpovedal 200 a nič sa nestalo.
fn present_or_null<'de, D>(de: D) -> Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    // `Value` rozlíši `null` od absencie (absencia = `default` sa vôbec
    // nevolá). `Option<…>` by `null` zrazil na `None` — serde to robí
    // **pred** tým, než vôbec zavolá `deserialize_with`, preto sa sem
    // nesmie dávať `Option`.
    Value::deserialize(de).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// Kľúčový cursor **podľa dátumu** — poctivé meno len tam, kde je
    /// kľúč `(date, id)`, teda transakcie. Účty a štítky stránkujú po
    /// mene, preto D-64 zaviedol `after_name`.
    #[serde(default)]
    pub after_date: Option<String>,
    /// D-64: kľúčové stránkovanie účtov a štítkov ide po **mene**
    /// (`(name, id) > (?, ?)`), nie po dátume. Staré meno `after_date`
    /// je na týchto routách zrušené bez aliasu a hlási 400.
    #[serde(default)]
    pub after_name: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub account_id: Option<String>,
    /// `1` vráti aj účty v koši (výchozí stav ich skrýva, aby bežný zoznam
    /// neukazoval zmazané položky).
    // `Option<String>`, nie `Option<bool>`: axum by pre „1“ vrátil
    // plain-text 400 a klient by nevedel, čo pokazil. Flatter klienti
    // posielajú `1`, prehliadač `true` — oboje je férové, povinné je len
    // to, aby to API porozumelo.
    #[serde(default)]
    pub include_trashed: Option<String>,
    /// D-64: štítky nemajú kôš, majú príznak `active` — pre ne je správne
    /// meno `include_inactive`. `include_trashed` ostáva poctivé meno pre
    /// účty a transakcie, kde kôš skutočne existuje.
    #[serde(default)]
    pub include_inactive: Option<String>,
    /// `1` pripojí k každému účtu vypočítaný zostatok k `as_of`; bez
    /// `as_of` to znamená **bez obmedz dátumu** (`ALL_TIMES`), nie dnes —
    /// inak by zoznam ukázal iné číslo než `/balance` (defekt A).
    #[serde(default)]
    pub with_balance: Option<String>,
    /// MYHSN-78: filter obľúbených pre navigátor („len obľúbené").
    /// `1`/`true` = len obľúbené, `0`/`false` = len neobľúbené, **bez
    /// parametra** = bez filtra (nie „len neobľúbené" — to by bol pre
    /// existujúceho klienta tichý zmenový filter). Rovnako ako
    /// `include_trashed` je to `Option<String>`, nie `Option<bool>`: axum
    /// by pre „1“ vrátil plain-text 400 bez kódu a klient by nevedel, čo
    /// pokazil.
    #[serde(default)]
    pub favorite: Option<String>,
    /// Filter štítkov: `A B` = AND, `A|B` = OR (karta MYHSN-80).
    #[serde(default)]
    pub tags: Option<String>,
    /// F18f rez 2: filter podľa hodnoty vlastného poľa. Platí **len** pre
    /// transakcie — na účtoch ho odmietame s kódom, nie tichým ignorovaním.
    /// Syntax a dôvody sú v `fields::parse_filter`.
    #[serde(default)]
    pub fields: Option<String>,
    #[serde(default)]
    pub as_of: Option<String>,
    /// MYHSN-78: **základ** zostatku — `all` (výchozí, všetky ne-zrušené) alebo
    /// `reconciled` (len položky odsúhlasené výpisom). Karta žiada „zostatok
    /// aktuálny, odsúhlasený, k dátumu, s/bez budúcich" — toto je ten druhý
    /// rozmer. Neznáma hodnota je 400 s kódom, nie tichý preklad na výchozí
    /// základ: tichý preklad by dal klientovi číslo, o ktorom si myslí, že je
    /// odsúhlasené, a nie je.
    #[serde(default)]
    pub basis: Option<String>,
    /// MYHSN-78: `1` zahrne aj položky **za hranicou** `as_of` (budúce). Bez
    /// `as_of` je hranica `ALL_TIMES` a nič nie je budúce, takže parameter sa
    /// nevzťahuje. Zámerné: „bez dátumu a bez budúcich" by
    /// znamenalo orezať na dnes, a to uzol nerobí — čas nesie operácia, nie
    /// uzol (D-35). Kto chce „dnes bez budúcich", pošle `as_of` na dnes.
    #[serde(default)]
    pub include_future: Option<String>,
    /// Dátum koša pri DELETE (YYYY-MM-DD). Nechat prázdný = dnes.
    #[serde(default)]
    pub on: Option<String>,
    /// WI 65 (F18n rez 1): **inclusive** dolná hranica rozsahu dátumov
    /// transakcií. Formát `YYYY-MM-DD`; neplatný tvar je 400 s kódom, nie
    /// tichá prázdna množina. Bez parametra sa nespráva žiadny filter —
    /// existujúce volanie sa správa identicky ako predtým (aditívne).
    #[serde(default)]
    pub from: Option<String>,
    /// WI 65: **inclusive** horná hranica rozsahu. `from > to` je chyba
    /// dopytu (`inverted_date_range`), nie prázdny výsledok — uzol nesmie
    /// predierať preklep klientovi ako „nemám nič“.
    #[serde(default)]
    pub to: Option<String>,
    /// WI 65: filter podľa id kategórie (presná zhoda, stĺpec projekcie
    /// `category_id` — nie `json_extract`, D-35). Neznáme id je 400 s
    /// kódom `category_not_found`.
    #[serde(default)]
    pub category_id: Option<String>,
}

/// WI 65 (F18n rezu 2): dopyt agregácie/reportu. Predikáty sú **tieto
/// isté** ako pri zozname — stavia ich `txn_filter_sql`, takže sa nemôžu
/// rozísť. Pribúda len rozmer `group_by`. `limit` tu zámerne nie je:
/// report nemá stránkovanie (žiadne `OFFSET`) — agreguje celú filtrovanú
/// množinu a strop počtu skupín je konštanta, ktorú odpoved sama hlási
/// (`truncated`). Kto potrebuje jemnejší pohľad, zužuje filter, nie
/// stránky.
#[derive(Debug, Deserialize)]
pub struct ReportQuery {
    /// Rozmer agregácie: `month` | `category` | `account`. Povinný:
    /// nevymenovaná hodnota je 400 s kódom `bad_group_by`, nie tichý
    /// výber výchozieho rozmeru — report bez rozmeru neexistuje.
    #[serde(default)]
    pub group_by: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub include_trashed: Option<String>,
    #[serde(default)]
    pub tags: Option<String>,
    #[serde(default)]
    pub fields: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub category_id: Option<String>,
    /// **WI 389 MR2 (aditívny opt-in):** pridať do odpovede SEKCIU `book_currency`
    /// — súčet reportu v base mene knihy. Vo výchozom stave (chýba / `0`) je
    /// odpoveď **bajt od bajtu** ako predtým; zapnutie (`1`/`true`/`yes`, ten
    /// istý parser `truthy` ako `include_trashed`) **PRIDÁVA** kľúč
    /// `book_currency` a nemení nič na existujúcich per-mena skupinách
    /// (`groups` zostáva nedotknutý — `report_sql`'s GROUP BY sa nemení).
    #[serde(default)]
    pub include_book_currency: Option<String>,
}

// --- pomocné ---------------------------------------------------------------

/// WI 65 rezu 2: **jedný zdroj pravdy** pre dynamické predikáty
/// transakcií (štítok, pole, rozsah, kategória). Zoznam (rez 1) a
/// agregácia (rez 2) musia vyberať tú istú množinu — dve kópie toho
/// istého SQL by sa časom rozšli a súčet reportu by ticho prestal sedieť
/// so súčtom riadkov tej istej množiny. Validácia je súčasťou funkcie:
/// zlý filter má na oboch cestách ten istý kód. Statické predikáty
/// (kniha, účet, trash) zostávajú v SQL volajúceho — ich poradové čísla
/// sa na oboch cestách líšia a nie je čo synchronizovať.
#[derive(Default)]
pub(super) struct FilterParams {
    tags: Option<String>,
    fields: Option<String>,
    from: Option<String>,
    to: Option<String>,
    category: Option<String>,
}

impl From<&ListQuery> for FilterParams {
    fn from(q: &ListQuery) -> Self {
        Self {
            tags: q.tags.clone(),
            fields: q.fields.clone(),
            from: q.from.clone(),
            to: q.to.clone(),
            category: q.category_id.clone(),
        }
    }
}

impl From<&ReportQuery> for FilterParams {
    fn from(q: &ReportQuery) -> Self {
        Self {
            tags: q.tags.clone(),
            fields: q.fields.clone(),
            from: q.from.clone(),
            to: q.to.clone(),
            category: q.category_id.clone(),
        }
    }
}

/// **WI 66 (F18o):** report builder je tretia čítacia cesta nad tou istou
/// množinou — `From` impl je tu, nie kópia logiky v builderi, aby aj
/// tretia cesta dedila ten istý zdroj pravdy predikátov.
impl From<&super::rest_report_builder::BuilderQuery> for FilterParams {
    fn from(q: &super::rest_report_builder::BuilderQuery) -> Self {
        Self {
            tags: q.tags.clone(),
            fields: q.fields.clone(),
            from: q.from.clone(),
            to: q.to.clone(),
            category: q.category_id.clone(),
        }
    }
}

/// **WI 351:** uložený filter je štvrtá cesta nad tou istou množinou
/// kritérií — impl je opäť **tu**, nie kópia logiky v `saved_filters`,
/// aby uloženie filtra dedilo ten istý zdroj pravdy predikátov (D-37,
/// podmienka 1 karty: `POST …/saved-filters` validuje tým istým
/// parserom ako `transactions/report`). `account_id` sa mapovať nemôže:
/// účet je statický predikát volajúcej cesty, nie dynamický predikát
/// parsera — ten o účtoch nič nevie, a preto ich ani uloženie, ani
/// report nevalidujú (životnosť rozhoduje až `saved_filters::resolve_params`
/// pri použití, podmienka 3).
impl From<&super::saved_filters::SavedFilterParams> for FilterParams {
    fn from(p: &super::saved_filters::SavedFilterParams) -> Self {
        Self {
            tags: p.tags.clone(),
            fields: p.fields.clone(),
            from: p.from.clone(),
            to: p.to.clone(),
            category: p.category_id.clone(),
        }
    }
}

/// Stavia WHERE-príspevok dynamických predikátov (štítky, polia, rozsah
/// dátumov, kategória) a ich väzby. `start` je poradové číslo prvej
/// väzby **za** statickými parametrami danej cesty — zoznam ich má sedem
/// (kľúč, kurzor, limit…), report štyri. Pevné číslo by posunulo väzby a
/// výsledok by bol zlý bez toho, aby niečo spadlo (rovnaké pravidlo,
/// aké zdokumentoval rezu 1 pri `fields`).
///
/// Vracia `(frag, vals)`; `vals` sa viažu presne v poradí, v akom sa
/// parametry objavujú v `frag` — volajúci ich len prilepí za statické.
///
/// **WI 66 (F18o):** `pub(super)` — report builder je tretia čítacia
/// cesta a musí dediť tú istú funkciu, nie jej kópiu; dve kópie by sa
/// časom rozšli a súčet buildera by ticho prestal sedieť so zoznamom.
pub(super) fn txn_filter_sql(
    store: &Store,
    book_id: &str,
    p: &FilterParams,
    start: usize,
) -> Result<(String, Vec<String>), ApiError> {
    // WI 65 (F18n rez 1): rozsah dátumov a kategória. Obe hranice sú
    // **inclusive** a obe sú aditívne: prázdna hodnota = žiadny filter,
    // takže SQL bez parametrov je správanie starších klientov. Dátum
    // berieme tak, ako ho poslal klient — uzol nepoužíva systémový čas
    // (D-35: čas nesie operácia, nie uzol; filter je výber, nie operácia).
    let from = p.from.clone().unwrap_or_default();
    let to = p.to.clone().unwrap_or_default();
    let category = p.category.clone().unwrap_or_default();
    for (name, value) in [("from", &from), ("to", &to)] {
        if !value.is_empty() && !accounts::is_iso_date(value) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!("parameter `{name}` musí byť dátum YYYY-MM-DD"),
                "bad_date_filter",
            ));
        }
    }
    if !from.is_empty() && !to.is_empty() && from > to {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "`from` je za `to` — prehodený rozsah je chyba dopytu, nie prázdny výsledok",
            "inverted_date_range",
        ));
    }
    if !category.is_empty() {
        // Neznáme id filtra musí mať kód: tichá prázdna množina by klientovi
        // tvrdila, že kategória existuje a len nič neobsahuje.
        let known: bool = store
            .read_conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM fin_category WHERE book_id = ?1 AND category_id = ?2)",
                params![&book_id, &category],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !known {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "kategória filtra neexistuje",
                "category_not_found",
            ));
        }
    }
    // filter štítkov sa stavia dynamicky, lebo počet podmienok závisí od
    // počtu termínov; alias `t` je potrebný pre korelovaný EXISTS
    let (terms, or) = p
        .tags
        .as_deref()
        .map(tags::parse_filter)
        .unwrap_or_default();
    let (tfrag, mut vals) = tags::filter_sql(&terms, or, start);
    // F18f rez 2: filter podľa hodnoty poľa. Viazanie pokračuje **za**
    // štítkami, preto začiatok závisí od ich počtu.
    let field_terms = p
        .fields
        .as_deref()
        .map(fields::parse_filter)
        .unwrap_or_default();
    let (ffrag, fvals) =
        fields::filter_sql(store.read_conn(), book_id, &field_terms, start + vals.len())
            .map_err(|e| ApiError::coded(StatusCode::BAD_REQUEST, e.message, e.code))?;
    vals.extend(fvals);
    // WI 65: rozsah a kategória sa viažu **za** field filter — rovnaké
    // pravidlo ako pre fields: začiatok závisí od počtu predchádzajúcich
    // dynamických podmienok, pevné číslo by posunulo väzby.
    let rng = start + vals.len();
    let frag = format!(
        "{tfrag} {ffrag} \
         AND (?{r1} = '' OR t.date >= ?{r1}) \
         AND (?{r2} = '' OR t.date <= ?{r2}) \
         AND (?{r3} = '' OR t.category_id = ?{r3})",
        r1 = rng,
        r2 = rng + 1,
        r3 = rng + 2
    );
    vals.extend([from, to, category]);
    Ok((frag, vals))
}

/// Kód chyby pre odmietnutú akciu: účty `not_manager`, transakcie
/// `not_member`. Rozhoduje rovnaká matica ako pri WS.
pub(super) fn require_action(
    store: &Store,
    book_id: &str,
    who: &Caller,
    action: &str,
) -> Result<(), ApiError> {
    let role = super::require_member(store, book_id, &who.account)?;
    if !super::role_allows(&role, action) {
        // spravuje slovnik (ucty, stitky) -> not_manager; zapisuje zaznam ->
        // not_member. Jedno miesto, aby WS a REST hlasili ten isty kod.
        let code = if accounts::is_manage_op(action)
            || tags::is_manage_tag_op(action)
            || fields::is_manage_field_op(action)
            || payees::is_manage_payee_op(action)
            || payee_rules::is_manage_rule_op(action)
            || super::categories::is_manage_category_op(action)
            // **WI 267 (F20.2 rez 2):** vydavky spravuje Vlastník/Správca —
            // WS (`expenses::gate`) aj REST hlásia `not_manager` (D-37).
            || super::expenses::is_manage_expense_op(action)
            // **WI 276 (F20.4 rez 2):** prepojenie platby s faktúrou
            // spravuje Vlastník/Správca — WS (`payment_pairing::gate`) aj
            // REST hlásia `not_manager` (D-37).
            || super::payment_pairing::is_manage_payment_link_op(action)
            // **WI 349 (F18k rez 2A):** inventúrku spravuje Vlastník/Správca
            // — WS (`assets::gate`) aj REST hlásia `not_manager`; tá istá
            // hladina, ktorú drží WS test `wi349_brana_rol_not_manager`.
            || super::assets::is_manage_asset_op(action)
            // **WI 350 (F18l MR b, zápis):** všetkých **sedem**
            // investičných write opov (`investments::INVESTMENT_OP_TYPES`:
            // `stock_create`/`stock_close`/`stock_reopen`,
            // `trade_buy`/`trade_sell`/`trade_cash`, `price_set`) spravuje
            // Vlastník/Správca a odmietnutie rolou nesie `not_manager` —
            // rozhodnutie riaditeľa (#5037) má pre investície **jeden
            // riadok matice** a klient rozlišuje KÓDOM, nie vetou (D-127).
            // Predikát sa menuje `is_investment_write_op`, nie
            // `is_manage_stock_op`, lebo meno s „stock" by nad obchodmi a
            // cenami klamalo. Bez rozšírenia na všetkých sedem by
            // `trade_buy` od čitateľa dostal `not_member`, kým WS
            // (`investments::gate:560-561`) po MR 130!250 hlási
            // `not_manager` — presný drift, ktorému D-37 bráni; pinuje ho
            // test `wi350w_parity_not_manager_vsetkych_sedem_opov_sa_rovná_ws`.
            // Predikát nedodáva doménový modul: `investments.rs` patrí
            // karte 428 a tento rez do neho nesmie siahnuť — dodáva ho
            // modul dverí `rest_stocks`.
            || super::rest_stocks::is_investment_write_op(action)
        {
            "not_manager"
        } else {
            "not_member"
        };
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            format!("rola {role} nesmie {action}"),
            code,
        ));
    }
    Ok(())
}

/// Datum `YYYY-MM-DD` z epoch sekund (UTC). Vlastna implementacia je
/// zamer: uzol nema v závislostiach datetime crate len pre jeden format a
/// `crates/finance` ma svoj typ `Date`. Je to `civil_from_days` (Hinnant) —
/// testovany na prestupnom roku, lebo presne tam rucne pocitani dni
/// najcastejsie klame.
pub fn iso_from_secs(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Dôvody odmietnutia z brány (`gate`) a validácie tvaru majú v reťazci
/// **kód pred dvojbodkou**. REST ich musí previesť na HTTP kód a JSON
/// `{"error","code"}` — inak by klient dostal 500 plain-text a
/// „zamknutá minulosť“ by vyzerala ako pád uzla. To nie je kozmetika:
/// bez toho sa chyba nedá ošetriť na kliente.
///
/// ## D-126 (#2232) — abeceda statusov a poradie kontrol (záväzné)
///
/// Triedy chýb a ich statusy (rovnaká abeceda pre všetky operácie):
/// 1. **tvar požiadavky** — 400 (formulárová: zlý formát hodnoty) alebo
///    422 (sémantický tvar, napr. XOR polí `category_and_split`);
/// 2. **existencia referencie** — 404 `*_not_found`;
/// 3. **použiteľnosť referencie** („existuje, ale nedá sa použiť“) — **vždy
///    422** (`category_trashed`, `payee_inactive`, `plan_currency`);
/// 4. **konflikt so stavom knihy** — 409 (verzia `expected_version`,
///    zámok obdobia `statement_locked`, duplicita `*_exists`/`txn_exists`).
///
/// Rola (403 `not_manager`/`not_member`) sa stráži hneď na vstupe, pred
/// všetkým okrem autentifikácie. **Prvá zlyhaná kontrola vyhráva** — chyba
/// z neskoršej vrstvy nesmie zakryť skoršiu (request naraz tvarovo aj
/// referenčne zlý → tvarová chyba, nie 404; merané testmi
/// `wi187_d126_*` v `crates/node/tests/finance_wi187_d126_order.rs`,
/// nadväzujúcich na 130!109 / WI 186). FE sa rozhoduje podľa poľa `code`
/// (D-68), status je sekundárny — preto zmena statusov bez kompatibilnej
/// vrstvy (MyHood nemá externých klientov).
///
/// Údajová závislosť, nie porušenie pravidla: `account_row` sa číta skôr
/// než tvar sumy, lebo škála `amount` je definovaná menou účtu — tvar
/// nemožno vyhodnotiť bez riadka. Pravidlo poradia platí pre kontroly,
/// ktoré nezávisia od načítaného riadka.
const REJECT_CODES: &[(&str, (StatusCode, &str))] = &[
    // **WI 149 (nález N3 z review BE !64):** `unknown_field` tu predtým
    // nebolo, a tak brána padla na vetvu „neznáme zavrhnutie“ so strojovým
    // kódom `rejected`. Status bol **422** aj pred zmenou (fallback v
    // `reject()`), takže táto položka nemení status — len prestáva klamať o
    // dôvode. Kód nie je 409: neznámy kľúč nie je konflikt so stavom knihy,
    // je to dopyt, ktorému nerozumieme. FE (D-68/D-75) rozlišuje odmietnutia
    // podľa kódu, nie podľa prekladateľného textu.
    //
    // **Poradie v tabuľke nie je kozmetika:** `reject()` prechádza tabuľku
    // po poradí a prvý `msg.contains(head)` vyhráva. Správa o neznamom
    // kľúči obsahuje zoznam povolených kľúčov, v ktorom je pri
    // `txn_update` aj slovo `expected_version` — keby bola táto položka až
    // za ním, doménové odmietnutie by dostalo **409 `expected_version`**.
    // Meria to unit test `reject_mapuje_unknown_field_pred_expected_version`
    // (priamo na `reject()`): pre `txn_create`/`txn_update` po HTTP odpovie
    // skôr DTO, takže táto vetva sa k HTTP dnes nedostane — a práve preto sa
    // poradie nedá odmerať integrným testom
    // (`wi149_txn_update_neznamy_kluc_422_a_nie_409` meria cez DTO len kód a
    // status, nie poradie — píše sa to v jeho vlastnom popise).
    //
    // **WI 206:** tento popis bol v súbore dvakrát — takmer identické bloky
    // líšili sa len vetou o teste; zlúčené do jedného. V tabuľke duplicitný
    // head nie je (merané: všetky hlavičky tabuľky sú unikátne), takže šlo o
    // duplicitný komentár, nie o chybu správania. Platí pre celú tabuľku:
    // **poradie je semantika a nový head sa vkladá na koniec, nie do stredu
    // (D-126)** — head vložený do stredu môže ticho ukradnúť `contains`
    // match inému kódu. Stráž proti duplicite head: unit test
    // `straz_reject_codes_neobsahuje_dvojity_head`.
    (
        "unknown_field",
        (StatusCode::UNPROCESSABLE_ENTITY, "unknown_field"),
    ),
    ("book_not_found", (StatusCode::NOT_FOUND, "book_not_found")),
    // **WI 349 (F18k rez 2A):** viazanie majetku na účet hlási
    // `asset_account_not_found` (`assets.rs:368`) — táto hlavička je
    // **nad** `account_not_found`, lebo správa `asset_account_not_found: …`
    // obsahuje `account_not_found` ako podreťazec a `reject()` číta tabuľku
    // po poradí: konkrétny head musí predchádzať svojmu superreťazcu.
    // Predpis v tabuľke je starší ako D-126 a platí v ňom dvakrát
    // (`project_name_exists` pred `project_name`,
    // `project_kind_immutable` pred `project_kind`). Zvyšok asset bloku je
    // na konci tabuľky (D-126: nový head na koniec) — táto jedna položka
    // nemôže byť inde. Merané: žiadna existujúca správa neobsahuje
    // `asset_account_not_found`, vloženie tu nikomu nič nekradne.
    (
        "asset_account_not_found",
        (StatusCode::NOT_FOUND, "asset_account_not_found"),
    ),
    (
        "account_not_found",
        (StatusCode::NOT_FOUND, "account_not_found"),
    ),
    ("txn_not_found", (StatusCode::NOT_FOUND, "txn_not_found")),
    ("not_manager", (StatusCode::FORBIDDEN, "not_manager")),
    ("not_member", (StatusCode::FORBIDDEN, "not_member")),
    (
        "statement_locked",
        (StatusCode::CONFLICT, "statement_locked"),
    ),
    // **WI 162 rez 2 (rozhodnutie riaditeľa #1730):** `expected_version`
    // zadaný v obálke `fin.op` **aj** v `data` s rôznymi hodnotami je
    // rozporuplný dopyt, nie konflikt so stavom knihy — uzol nevie, ktorú
    // stranu myslel, a **nesmie** si ticho vybrať (D-64). Preto 422 a nie
    // 409: 409 tvrdí, že sme dopytu porozumeli a prekáža mu verzia riadka.
    //
    // **Poradie v tabuľke je load-bearing:** hlavička tejto položky obsahuje
    // `expected_version` ako podslovu, a `reject()` berie prvý `contains`.
    // Položka preto MUSÍ stáť pred `("expected_version", CONFLICT, …)`,
    // inak ju prehltne staršia položka a klient dostane 409
    // `expected_version` namiesto 422 `expected_version_conflict` — teda
    // presne tú tichú precedenciu, ktorú rozhodnutie zakazuje. Meria to
    // unit test `reject_mapuje_expected_version_conflict_pred_expected_version`
    // (rovnaký dôvod ako pri `unknown_field`: poradie sa nedá odmerať
    // integrným testom, lebo REST DTO má jediné `expected_version` a
    // konflikt cez neho nevznikne — vzniká len na WS ceste).
    (
        "expected_version_conflict",
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "expected_version_conflict",
        ),
    ),
    (
        "expected_version",
        (StatusCode::CONFLICT, "expected_version"),
    ),
    ("duplicate_name", (StatusCode::CONFLICT, "duplicate_name")),
    ("account_exists", (StatusCode::CONFLICT, "account_exists")),
    // F18e: stitky — konflikt je stav, nie chyba klienta v tvare 422.
    // `tag_in_use` a `tag_inactive` su presne ten pripad, kedy je tele
    // operacia v poriadku a prekazi ju stav (pouzity / neaktivny stitok).
    ("tag_not_found", (StatusCode::NOT_FOUND, "tag_not_found")),
    ("tag_in_use", (StatusCode::CONFLICT, "tag_in_use")),
    ("tag_inactive", (StatusCode::CONFLICT, "tag_inactive")),
    (
        "tag_not_attached",
        (StatusCode::CONFLICT, "tag_not_attached"),
    ),
    ("tag_exists", (StatusCode::CONFLICT, "tag_exists")),
    // F18e rez 1 (WI 124): príjemcovia. `payee_not_found` je 404 (odkazuje sa
    // na niečo, čo nie je). **D-126 (#2232):** `payee_inactive` je **422** —
    // „referencia existuje, ale je nepoužiteľná“ (príjemca existuje, len
    // zrušenie bráni novému priradeniu, D-09) je tá istá trieda ako
    // `category_trashed`; 409 vyhradzuje konflikt so stavom knihy. Kód je
    // **samostatný** oproti `tag_not_found`, klient potrebuje vedieť, ktoré
    // slovníkové pole nefunguje (D-68: FE vetví podľa kódu, status zmenený
    // bez kompatability — MyHood nemá externých klientov).
    (
        "payee_not_found",
        (StatusCode::NOT_FOUND, "payee_not_found"),
    ),
    (
        "payee_inactive",
        (StatusCode::UNPROCESSABLE_ENTITY, "payee_inactive"),
    ),
    // **D-125 (WI 125 follow-up, #2043):** priradenie novej transakcie k
    // kategórii v koši = 422 `category_trashed`. Status **422** si vyžiadal
    // riaditeľ výslovne a **D-126 (#2232)** neskôr zjednotilo aj paralelný
    // `payee_inactive` na 422 — trieda „referencia existuje, ale je
    // nepoužiteľná“ má jeden status. Mená kódov sa nespájajú (D-68/D-75:
    // klient rozlišuje dôvod po kóde).
    (
        "category_trashed",
        (StatusCode::UNPROCESSABLE_ENTITY, "category_trashed"),
    ),
    ("payee_exists", (StatusCode::CONFLICT, "payee_exists")),
    // Pravidlá **mena** sú chyba dopytu, nie konflikt so stavom knihy: 400 a
    // vlastný kód (rovnaká abeceda ako `amount_format` / `field_value_format`
    // — zlý tvar hodnoty, nie prekážka v stave). Bez tohto mapovania by
    // klient dostal generické `rejected` a nedokázal by nadviazať. Karta
    // vymenovala len not_found/inactive; toto je rozhodnutie navyš a testuje
    // sa v `wi124_request_fixtures_držia_skutočný_handler`.
    ("payee_name", (StatusCode::BAD_REQUEST, "payee_name")),
    // F18e rez 1 (WI 56): vnorené kategórie. `category_not_found` je 404
    // (odkazuje sa na niečo, čo nie je), `category_exists`/`category_cycle`/
    // `category_depth_exceeded` sú 409 (prekáža stav stromu, nie tvar
    // dopytu), `category_name`/`category_kind` sú 400 (zlý tvar hodnoty,
    // rovnaká abeceda ako `payee_name`). Kódy sú samostatné oproti tagom/
    // príjemcom — klient musí vedieť, ktoré slovníkové pole nefunguje.
    (
        "category_not_found",
        (StatusCode::NOT_FOUND, "category_not_found"),
    ),
    ("category_exists", (StatusCode::CONFLICT, "category_exists")),
    ("category_cycle", (StatusCode::CONFLICT, "category_cycle")),
    (
        "category_depth_exceeded",
        (StatusCode::CONFLICT, "category_depth_exceeded"),
    ),
    // **WI 125 (F18e rez 2):** `category_not_empty` je **409**, nie 400 —
    // kategória existuje a dopytu rozumieme, len jej **stav** (má deti)
    // prekáža. Presná analógia je `tag_in_use` / `payee_in_use` (409):
    // bez kódu by FE dostal fallback `rejected` a používateľ by nevedel,
    // či má zmazať podstrom, alebo je to preklep (D-68: FE mapuje kód).
    (
        "category_not_empty",
        (StatusCode::CONFLICT, "category_not_empty"),
    ),
    // **WI 125:** chýbajúci kľúč `trashed_on` je neúplný dopyt, nie konflikt
    // so stavom knihy → 400 (tá istá úroveň ako `category_name`, ktoré je
    // tiež o chybnom zadaní pola). `account_trash` má tú istú stráž
    // (accounts.rs:1557) a **kód pre ňu v tabuľke nie je** — to je
    // existujúca medzira, nie chyba tejto karty; evidujem ju samostatne.
    (
        "trashed_on_required",
        (StatusCode::BAD_REQUEST, "trashed_on_required"),
    ),
    ("category_name", (StatusCode::BAD_REQUEST, "category_name")),
    ("category_kind", (StatusCode::BAD_REQUEST, "category_kind")),
    // F18f (MYHSN-81): vlastné polia. Konflikt = stav (pole sa používa,
    // voľba leží v hodnotách, typ je nemenný), zlý tvar hodnoty = 400.
    // `field_value_format` je **odlišný kód od `amount_format`** (D-75):
    // peniaze majú svoju definíciu a vlastné desatinné pole nie je mena —
    // zlúčiť ich znamenalo dve definície peňazí (rozhodnutie na WI 57).
    (
        "field_not_found",
        (StatusCode::NOT_FOUND, "field_not_found"),
    ),
    ("field_exists", (StatusCode::CONFLICT, "field_exists")),
    ("field_in_use", (StatusCode::CONFLICT, "field_in_use")),
    ("field_inactive", (StatusCode::CONFLICT, "field_inactive")),
    ("option_in_use", (StatusCode::CONFLICT, "option_in_use")),
    (
        "field_kind_immutable",
        (StatusCode::CONFLICT, "field_kind_immutable"),
    ),
    (
        "entity_not_found",
        (StatusCode::BAD_REQUEST, "entity_not_found"),
    ),
    (
        "entity_kind_unsupported",
        (StatusCode::BAD_REQUEST, "entity_kind_unsupported"),
    ),
    (
        "field_value_format",
        (StatusCode::BAD_REQUEST, "field_value_format"),
    ),
    // `tag_merge:` NEmapujeme: zlúčenie so samým sebou je zlý dopyt, nie
    // konflikt stavu, a 422 s dôvodom je pre klienta užitočnejšie ako 409.
    ("type_immutable", (StatusCode::CONFLICT, "type_immutable")),
    // **WI 496:** `asset_not_trashed` MUSÍ stáť pred `not_trashed`. `reject()`
    // berie prvý `contains` v poradiu tabuľky a `not_trashed` je podslovom
    // správy `asset_not_trashed: …` — bez tohto riadku by obnova živého
    // majetku dostala cudzí kód `not_trashed` (D-127: klient vetví podľa
    // kódu). Trieda 409 = konflikt so **stavom knihy**, tá istá ako
    // `asset_trashed`/`project_trashed`/`tx_trashed`.
    (
        "asset_not_trashed",
        (StatusCode::CONFLICT, "asset_not_trashed"),
    ),
    ("not_trashed", (StatusCode::CONFLICT, "not_trashed")),
    // **WI 275 (D-159, D-75):** neznáma mena bez deklarovanej mierky.
    // `currency_scale_unknown` je **samostatný kód** oproti `currency_scale`:
    // ten hovorí „mierka nesedí / suma je mimo mierky“, tento hovorí
    // „mierka chýba a uzol ju odmieta domýšľať“ (D-68: FE vetví podľa
    // kódu; D-64: chyba je menovaná). Status 400 — zlý dopyt, nie konflikt
    // so stavom knihy (tá istá abeceda ako `currency_scale`/`amount_format`).
    // **D-126 (#2232):** nový head obsahuje `currency_scale` ako podslovu
    // a `reject()` berie **prvý** `msg.contains(head)` — položka preto
    // **musí** stáť pred `("currency_scale", …)`, inak by odmietnutie
    // dostalo cudzí kód. Rovnaký dôvod má `expected_version_conflict`
    // pred `expected_version`. Merané v
    // `reject_mapuje_currency_scale_unknown_pred_currency_scale`.
    (
        "currency_scale_unknown",
        (StatusCode::BAD_REQUEST, "currency_scale_unknown"),
    ),
    (
        "currency_scale",
        (StatusCode::BAD_REQUEST, "currency_scale"),
    ),
    // **D-75:** kanonický tvar sumy (presne `scale` desatinných miest).
    // Kód musí byť samostatný: `currency_scale` hovorí „škála nesedí“,
    // `amount_format` hovorí „zadaj sumu v kanonickom tvare“ a klient na to
    // nadväzuje odlišnou výzvou. Zameniť ich znamená stratiť informáciu,
    // ktorá bola celým zmyslom rozhodnutia.
    ("amount_format", (StatusCode::BAD_REQUEST, "amount_format")),
    (
        "historical_type",
        (StatusCode::BAD_REQUEST, "historical_type"),
    ),
    // F18d rez 2 (MYHSN-79): split. Rozdiel oproti tagom: tu neprekáža **stav
    // knihy**, ale samotné telo dopytu — riadky, ktoré neuzatvárajú sumu, sú
    // zlý dopyt (400), nie konflikt (409). Kódy sú tie isté ako v `reason` z
    // brány aj zo `validate_splits_shape` (jedna abeceda pre WS aj REST).
    ("split_too_few", (StatusCode::BAD_REQUEST, "split_too_few")),
    (
        "split_row_zero",
        (StatusCode::BAD_REQUEST, "split_row_zero"),
    ),
    (
        "split_sum_mismatch",
        (StatusCode::BAD_REQUEST, "split_sum_mismatch"),
    ),
    (
        "split_overflow",
        (StatusCode::BAD_REQUEST, "split_overflow"),
    ),
    (
        "split_id_duplicate",
        (StatusCode::BAD_REQUEST, "split_id_duplicate"),
    ),
    (
        "category_and_split",
        (StatusCode::BAD_REQUEST, "category_and_split"),
    ),
    // **WI 90 (cross-book prevod):** `rate_unavailable` = meny zdrojového a
    // cieľového účtu sa nezhodujú a **operácia nenesie kurz** — 422,
    // operáciu sme pochopili, ale bez kurzu prevod meny nedokážeme aplikovať.
    // Kód sa od rezu F18 FX **nemení**: s kurzom cesta prejde, bez neho
    // dostane klient ten istý kód ako predtým. `txn_exists`
    // = kolízia `tx_id` niektorej nohy: aplikácia používa `INSERT OR IGNORE`
    // (tá istá operácia sa rebuilduje z dvoch kanálov), preto kolíziu musí
    // chytiť brána — 409, konflikt so stavom knihy.
    (
        "rate_unavailable",
        (StatusCode::UNPROCESSABLE_ENTITY, "rate_unavailable"),
    ),
    // **WI 90 F18 FX (rez 1):** abeceda kurzu. `fx_rate_invalid` je chyba
    // tela dopytu (400, rovnako ako iné tvarové kódy — kurz je zlý bez
    // ohľadu na stav knihy). `fx_rate_unneeded` a `fx_pair_mismatch` sú
    // dopyty, ktoré uzol nedokáže aplikovať, bez toho aby o operácii klamal
    // (422). Rozsah i64 po prepočte vracia `currency_scale` — existujúci kód,
    // žiadny nový kód pre tú istú výpoveď.
    (
        "fx_rate_invalid",
        (StatusCode::BAD_REQUEST, "fx_rate_invalid"),
    ),
    (
        "fx_rate_unneeded",
        (StatusCode::UNPROCESSABLE_ENTITY, "fx_rate_unneeded"),
    ),
    (
        "fx_pair_mismatch",
        (StatusCode::UNPROCESSABLE_ENTITY, "fx_pair_mismatch"),
    ),
    ("txn_exists", (StatusCode::CONFLICT, "txn_exists")),
    // **WI 150 (nález N5 z WI 123):** `same_book` tu predtým nebolo, a tak
    // brána padla na vetvu „neznáme zavrhnutie“ so strojovým kódom
    // `rejected`. Status ostáva **422** — presne ten vráti aj dnes, takže
    // táto položka nemení správanie, len prestáva klamať o dôvode. Kód nie
    // je 409: nejde o konflikt so stavom knihy, ale o dopyt, ktorý nie je
    // prevodom (vnútri jednej knihy je to split alebo prenos). FE (D-68)
    // rozlišuje odmietnutia podľa kódu, nie podľa prekladateľného textu —
    // bez tohto kódu by používateľ uvidel všeobecné zlyhanie.
    ("same_book", (StatusCode::UNPROCESSABLE_ENTITY, "same_book")),
    // **WI 162 (karta, bod 2):** `account_immutable` tu predtým nebolo, a tak
    // brána padla na vetvu „neznáme zavrhnutie“ so strojovým kódom `rejected`.
    // **Zmerané pred zmenou** (unit test `reject_mapuje_account_immutable_a_nie_rejected`
    // a integrný `wi162_txn_update_account_id_vracia_kod_account_immutable`):
    // odpoveď bola **422** `{"code":"rejected","error":"modul: account_immutable:
    // transakcia sa neda presunut medzi uctami (iný rez)"}`. Nová položka má
    // preto 422 — status sa **nemení**, mení sa len kód, podľa ktorého FE
    // rozlišuje odmietnutia (D-68/D-75: text sa prekladá a nie je stabilný
    // identifikátor). Kód nie je 409: nejde o konflikt so stavom knihy, ale o
    // dopyt, ktorého časť uzol nikdy nedokáže aplikovať (transakciu nemožno
    // presunúť medzi účtami — iný rez).
    //
    // **Poradie tu rozhodovať nemôže a obe strany meria unit test:** správa
    // brány neobsahuje žiadnu inú hlavičku tabuľky — `account_not_found` nie je
    // jej podslovom, hoci obe začínajú na „account“ — a naopak hlavička
    // `account_immutable` nie je podslovom správy o `account_not_found`.
    // Položka je preto na konci, kde ju nič neprečítava skôr.
    (
        "account_immutable",
        (StatusCode::UNPROCESSABLE_ENTITY, "account_immutable"),
    ),
    // **F18g rez 1 (MYHSN-82 / WI 58):** prílohy. Abeceda je rovnaká ako
    // inde: 404 = odkazuje sa na niečo, čo nie je (`tx_not_found`,
    // `media_not_found`, `attachment_not_found`), 409 = prekáža stav
    // (`media_attached` — blob už nie je pominuteľný, `attachment_exists`,
    // `tx_trashed`), 403 = cudzí blob (`media_foreign`), 410 = TTL
    // media vrstvy vypršala (`media_expired`), 413 = jeden blob cez limit
    // (`attachment_too_large`), **507 = kvóta knihy** (`quota_exceeded` —
    // rovnaký status ako `507 Insufficient Storage` pri kvóte media
    // vrstvy, D-25), 422 = klamanie o veľkosti (`size_mismatch`),
    // 400 = zlý tvar hodnoty (`attachment_name`, `attachment_mime`).
    // `quota_exceeded` je **per kniha** a sčítava naprieč účtami členov —
    // odlišná kvóta od `[media] max_bytes_per_account` (trieda 0).
    ("tx_not_found", (StatusCode::NOT_FOUND, "tx_not_found")),
    ("tx_trashed", (StatusCode::CONFLICT, "tx_trashed")),
    (
        "media_not_found",
        (StatusCode::NOT_FOUND, "media_not_found"),
    ),
    ("media_attached", (StatusCode::CONFLICT, "media_attached")),
    ("media_expired", (StatusCode::GONE, "media_expired")),
    ("media_foreign", (StatusCode::FORBIDDEN, "media_foreign")),
    // **WI 532 (D-100 #6414):** bločky k výdavkom. Tieto dve hlavičky
    // musia stáť **pred** `attachment_not_found`/`attachment_exists` —
    // `reject()` berie prvý `contains` a hlavička `expense_attachment_*`
    // obsahuje `attachment_*` ako podslov; v opačnom poradí by chyby
    // bločku dostali kód prílohy transakcie (D-64: klient sa rozhoduje
    // podla kódu). Triedy statusov sú tie isté ako u príloh: 404 =
    // existencia, 409 = kolízia kľúča.
    (
        "expense_attachment_not_found",
        (StatusCode::NOT_FOUND, "expense_attachment_not_found"),
    ),
    (
        "expense_attachment_exists",
        (StatusCode::CONFLICT, "expense_attachment_exists"),
    ),
    (
        "attachment_not_found",
        (StatusCode::NOT_FOUND, "attachment_not_found"),
    ),
    (
        "attachment_exists",
        (StatusCode::CONFLICT, "attachment_exists"),
    ),
    (
        "attachment_too_large",
        (StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large"),
    ),
    (
        "quota_exceeded",
        (StatusCode::INSUFFICIENT_STORAGE, "quota_exceeded"),
    ),
    (
        "size_mismatch",
        (StatusCode::UNPROCESSABLE_ENTITY, "size_mismatch"),
    ),
    (
        "attachment_name",
        (StatusCode::BAD_REQUEST, "attachment_name"),
    ),
    (
        "attachment_mime",
        (StatusCode::BAD_REQUEST, "attachment_mime"),
    ),
    // **F18i rez 2 (WI 60):** abeceda hromadného odsúhlasenia. Kódy sú presné
    // hlavičky `ModuleOpError.reason` z `accounts.rs` (`reconcile_ids`,
    // validačné rameno `txn_reconcile`) a všetky sú **400**: ide o tvar
    // dopytu, nie o konflikt so stavom knihy (409) a nie o dopyt, ktorému
    // rozumieme ale nedokážeme ho aplikovať (422). `txn_not_found` už v
    // tabuľke je (404) a brána ho používa aj pre položku v koši —
    // odsúhlasenie v koši položené transakcie je rovnaký prípad ako jej
    // zmazanie: klient ju má najprv obnoviť.
    //
    // **Poradie nie je ľubovoľné** (`reject()` berie prvý `contains`): tieto
    // hlavičky sú na konci, pretože žiadna skoršia hlavička nie je podslovom
    // ich správ (`tx_id_duplicate` ≠ `split_id_duplicate`, líšia sa prvým
    // slovom; `invalid_status` sa v žiadnej inej správe nevyskytuje) a
    // naopak. Meria to `finance_f18i_rez2_rest.rs` — každý kód samostatne,
    // aby test neodhalil len „nejaké 400“.
    ("empty_tx_ids", (StatusCode::BAD_REQUEST, "empty_tx_ids")),
    (
        "too_many_tx_ids",
        (StatusCode::BAD_REQUEST, "too_many_tx_ids"),
    ),
    (
        "tx_id_duplicate",
        (StatusCode::BAD_REQUEST, "tx_id_duplicate"),
    ),
    (
        "invalid_status",
        (StatusCode::BAD_REQUEST, "invalid_status"),
    ),
    // `followup_too_long` / `followup_control_chars` nevznikajú z
    // odsúhlasenia (to `followup` nesiaha — D-64) ale z `check_meta_text` na
    // `txn_create`/`txn_update`, kde má formát `{key}_too_long` /
    // `{key}_control_chars`. Pred touto mapou padli na všeobecné `rejected`;
    // FE (D-68) potrebuje rozlíšiť „follow-up je príliš dlhý“ od
    // „uzol odmietol nečo“.
    (
        "followup_too_long",
        (StatusCode::BAD_REQUEST, "followup_too_long"),
    ),
    (
        "followup_control_chars",
        (StatusCode::BAD_REQUEST, "followup_control_chars"),
    ),
    // **F18j rez 2 (MYHSN-85 / WI 61):** abeceda rozpočtov. Kódy sú presné
    // hlavičky `ModuleOpError.reason` z `budgets.rs` a obe sú **400**: zlý
    // tvar hodnoty (obdobie mimo rozsahu; mena, ktorá nie je mena knihy),
    // nie konflikt so stavom knihy (409) a nie dopyt, ktorému rozumieme
    // ale nevieme ho aplikovať (422) — rovnaká abeceda ako `category_kind`
    // či `currency_scale`. Zvyšok rozpočtovej abecedy sú existujúce kódy:
    // `category_not_found` (404), `amount_format` (400, mierka),
    // `not_manager` (403), `book_not_found` (404), `unknown_field` (422).
    // Bez tejto mapy by klient dostal fallback 422 `rejected` a nedokázal
    // by nadviazať (D-68).
    ("budget_period", (StatusCode::BAD_REQUEST, "budget_period")),
    (
        "budget_currency",
        (StatusCode::BAD_REQUEST, "budget_currency"),
    ),
    // **WI 59 (blocker M2 z !88):** nezhoda meny plánu a meny účtu.
    // **D-126 (#2232):** **422**, nie 400 — nie je to zlý tvar hodnoty
    // (menu ako reťazec je v poriadku), je to **nezhoda s cieľovým účtom**:
    // plánu rozumieme, len peniaze v inom jazyku nedávajú zmysel voči menu
    // účtu (D-35: transakcia dedí menu účtu, plán nesmie mieriť na inú
    // menu). Trieda „použiteľnosť referencie“ = 422; 409 ostáva len pre
    // súbežnosť/stav knihy.
    // Hlavička `plan_currency` nie je podslovom žiadnej inej správy ani
    // naopak — poradie tu rozhodovať nemôže, položka je na konci.
    (
        "plan_currency",
        (StatusCode::UNPROCESSABLE_ENTITY, "plan_currency"),
    ),
    // **WI 262 (F20.1 rez 1):** abeceda faktúr. Nové hlavičky idú **na
    // koniec** (D-126): vloženie doprostred môže ticho ukradnúť `contains`
    // zápas položke, ktorá bola predtým v poriadku — meria
    // `wi149_poradie_v_reject_codes` a
    // `straz_reject_codes_neobsahuje_dvojity_head`.
    // **Poradie vnútri bloku** je viazané na substring: `reject()` berie
    // **prvý** `contains`, preto musia byť dlhšie hlavičky pred svojimi
    // kratšími nadradencami — `invoice_number_exists` pred `invoice_number`
    // a `invoice_kind_immutable` pred `invoice_kind`. Inak by 409 konflikt
    // padol na 400 tvarovú chybu a FE (D-68) by dostal zlú výzvu.
    // `invoice_item_seq` a `invoice_items` sa navzájom neobsahujú, poradie
    // medzi nimi nerozhoduje. Triedy statusov (D-126): 409 konflikt so
    // stavom knihy, 404 existencia referencie, 400 tvar dopytu.
    // `counterparty_not_found` je **404** pre chýbajúceho aj vyhodeného
    // odberateľa — karta F20.1 pozná jeden kód (`fin_payee` nemá koš, má
    // `active`, a priradiť neexistujúceho odberateľa je tá istá chyba
    // klientovej voľby). Odchýlka od `payee_inactive` (422) je vedomá:
    // tam ide o *existujúcu, ale nepoužiteľnú* referenciu v transakcii,
    // tu o referenciu, ktorú faktúra nemohla získať.
    (
        "invoice_number_exists",
        (StatusCode::CONFLICT, "invoice_number_exists"),
    ),
    (
        "invoice_kind_immutable",
        (StatusCode::CONFLICT, "invoice_kind_immutable"),
    ),
    ("invoice_trashed", (StatusCode::CONFLICT, "invoice_trashed")),
    ("invoice_exists", (StatusCode::CONFLICT, "invoice_exists")),
    (
        "counterparty_not_found",
        (StatusCode::NOT_FOUND, "counterparty_not_found"),
    ),
    (
        "invoice_not_found",
        (StatusCode::NOT_FOUND, "invoice_not_found"),
    ),
    (
        "invoice_item_seq",
        (StatusCode::BAD_REQUEST, "invoice_item_seq"),
    ),
    ("invoice_items", (StatusCode::BAD_REQUEST, "invoice_items")),
    ("invoice_kind", (StatusCode::BAD_REQUEST, "invoice_kind")),
    (
        "invoice_number",
        (StatusCode::BAD_REQUEST, "invoice_number"),
    ),
    ("invoice_date", (StatusCode::BAD_REQUEST, "invoice_date")),
    (
        "invoice_currency",
        (StatusCode::BAD_REQUEST, "invoice_currency"),
    ),
    (
        "invoice_amount",
        (StatusCode::BAD_REQUEST, "invoice_amount"),
    ),
    ("invoice_tax", (StatusCode::BAD_REQUEST, "invoice_tax")),
    ("invoice_note", (StatusCode::BAD_REQUEST, "invoice_note")),
    // **WI 262 F20.1 — M1 nález #3237 (druhý commit):** abeceda dvoch
    // povinných fixov migrácie. Obe hlavičky idú **na koniec** tabuľky
    // (D-126: hlavička vložená doprostred môže ticho ukradnúť `contains`
    // zápas položke, ktorá bola predtým v poriadku — meria
    // `wi149_poradie_v_reject_codes`). Obe sú **400 forma dopytu**:
    // `invoice_counterparty_required` **nie** je 404, lebo klient
    // referenciu *neposlal* (doklad je tvarovo nedokončený) — chýbajúca,
    // ale menovaná referencia je `counterparty_not_found` (404) vyššie;
    // `invoice_sum_mismatch` **nie** je 409, lebo nesedí hodnota dopytu,
    // nie súbežnosť či stav knihy. Meria `finance_wi262_invoices.rs`
    // priamo cez REST, takže test chytí aj prípadnú krádež `contains`.
    //
    // **Žiadna kolízia hlavičiek:** `invoice_sum_mismatch` neobsahuje
    // `size_mismatch` ani `split_sum_mismatch` a naopak;
    // `invoice_counterparty_required` neobsahuje `counterparty_not_found`.
    // Stráž na duplicitu head: `straz_reject_codes_neobsahuje_dvojity_head`.
    (
        "invoice_counterparty_required",
        (StatusCode::BAD_REQUEST, "invoice_counterparty_required"),
    ),
    (
        "invoice_sum_mismatch",
        (StatusCode::BAD_REQUEST, "invoice_sum_mismatch"),
    ),
    // **WI 265 (F20.3):** projekty a nákladové strediská — blok na **konci**
    // (D-126: vložiť doprostred môže ticho ukradnúť `contains` zápas
    // položke, ktorá bola predtým v poriadku — meria
    // `wi149_poradie_v_reject_codes`). **Poradie vnútri bloku:** dlhšie
    // hlavičky pred kratšími nadradencami — `project_name_exists` pred
    // `project_name`, `project_kind_immutable` pred `project_kind`.
    // Triedy statusov (D-126): 409 konflikt so stavom knihy
    // (`project_name_exists`, `project_trashed`, `project_kind_immutable`,
    // `project_exists`), 404 existencia referencie (`project_not_found` —
    // **jeden kód pre chýbajúci aj vyhodený projekt**: karta F20.3
    // pozná jedinú chybu viazania, referencia vedie do nikam; vzor
    // `counterparty_not_found` pri faktúrach), 400 forma dopytu
    // (`project_kind`, `project_name`, `project_note`, `project_date`).
    // **Žiadna kolízia s existujúcimi hlavičkami:** `project_*` sa
    // nevyskytuje v žiadnej inej hlavičke a naopak. Stráž na duplicitu
    // head: `straz_reject_codes_neobsahuje_dvojity_head`.
    (
        "project_name_exists",
        (StatusCode::CONFLICT, "project_name_exists"),
    ),
    (
        "project_kind_immutable",
        (StatusCode::CONFLICT, "project_kind_immutable"),
    ),
    ("project_trashed", (StatusCode::CONFLICT, "project_trashed")),
    ("project_exists", (StatusCode::CONFLICT, "project_exists")),
    (
        "project_not_found",
        (StatusCode::NOT_FOUND, "project_not_found"),
    ),
    ("project_kind", (StatusCode::BAD_REQUEST, "project_kind")),
    ("project_name", (StatusCode::BAD_REQUEST, "project_name")),
    ("project_note", (StatusCode::BAD_REQUEST, "project_note")),
    ("project_date", (StatusCode::BAD_REQUEST, "project_date")),
    // **WI 267 (F20.2 rez 2):** abeceda vydavkov. Nové hlavičky idú **na
    // koniec** (D-126: vložená doprostred môže ticho ukradnúť `contains`
    // položke, ktorá bola predtým v poriadku — meria
    // `straz_reject_codes_neobsahuje_dvojity_head`). Poradie vnútri bloku
    // viaže substringy, lebo `reject()` berie **prvý** `contains`:
    // `expense_status_terminal` pred `expense_status`,
    // `expense_currency_mismatch` pred `expense_currency`,
    // `expense_trashed_on` pred `expense_trashed`. Triedy (D-126):
    // 403 = rola/naprávnosť (`expense_self_approval_forbidden` — zadávateľ
    // nesmie schváliť sám seba, je to zákaz konania, nie konflikt stavu;
    // **ten istý kód** ako doménová `CODE_SELF_APPROVAL_FORBIDDEN` z WI 264
    // — pravidlá sa po rebaze nekonia v dvoch menách, rovnako
    // `expense_status_terminal` nahradil pôvodné `expense_not_pending`:
    // podmienka je tá istá, neschvaľovateľný vydavok je v koncovom stave),
    // 409 = konflikt so stavom knihy (`expense_version_conflict`,
    // `expense_duplicate_approver`, `expense_status_terminal`,
    // `expense_trashed`, `expense_exists`, `expense_policy_invalid` —
    // kniha má nastavenú politiku, ktorú nedokážeme použiť),
    // 404 = existencia referencie (`expense_not_found`),
    // 422 = referencia existuje, ale nedáva zmysel voči knihe
    // (`expense_currency_mismatch` — tá istá trieda ako `plan_currency`),
    // 400 = tvar dopytu (zvyšok). `expense_account_required` je **400**
    // ako `invoice_counterparty_required` (klient referenciu *neposlal*),
    // nie 404. `account_not_found` (404) už v tabuľke je a je podslovom
    // apply-time hlavičky `expense_account_not_found` — mapuje sa na
    // existujúci kód, nový head preto nevzniká.
    (
        "expense_self_approval_forbidden",
        (StatusCode::FORBIDDEN, "expense_self_approval_forbidden"),
    ),
    (
        "expense_policy_invalid",
        (StatusCode::CONFLICT, "expense_policy_invalid"),
    ),
    (
        "expense_version_conflict",
        (StatusCode::CONFLICT, "expense_version_conflict"),
    ),
    (
        "expense_duplicate_approver",
        (StatusCode::CONFLICT, "expense_duplicate_approver"),
    ),
    (
        "expense_rejection_reason_required",
        (StatusCode::BAD_REQUEST, "expense_rejection_reason_required"),
    ),
    (
        "expense_account_required",
        (StatusCode::BAD_REQUEST, "expense_account_required"),
    ),
    (
        "expense_status_terminal",
        (StatusCode::CONFLICT, "expense_status_terminal"),
    ),
    (
        "expense_currency_mismatch",
        (StatusCode::UNPROCESSABLE_ENTITY, "expense_currency_mismatch"),
    ),
    (
        "expense_trashed_on",
        (StatusCode::BAD_REQUEST, "expense_trashed_on"),
    ),
    ("expense_trashed", (StatusCode::CONFLICT, "expense_trashed")),
    ("expense_exists", (StatusCode::CONFLICT, "expense_exists")),
    (
        "expense_not_found",
        (StatusCode::NOT_FOUND, "expense_not_found"),
    ),
    (
        "expense_amount_positive",
        (StatusCode::BAD_REQUEST, "expense_amount_positive"),
    ),
    (
        "expense_receipt_ref",
        (StatusCode::BAD_REQUEST, "expense_receipt_ref"),
    ),
    (
        "expense_requester",
        (StatusCode::BAD_REQUEST, "expense_requester"),
    ),
    ("expense_decision", (StatusCode::BAD_REQUEST, "expense_decision")),
    ("expense_status", (StatusCode::BAD_REQUEST, "expense_status")),
    ("expense_purpose", (StatusCode::BAD_REQUEST, "expense_purpose")),
    (
        "expense_currency",
        (StatusCode::BAD_REQUEST, "expense_currency"),
    ),
    ("expense_reason", (StatusCode::BAD_REQUEST, "expense_reason")),
    // **WI 276 (F20.4 rez 2):** prepojenie platby s faktúrou (D-126 —
    // dlhší head pred kratšou predslovou: `payment_link_currency_mismatch`
    // pred `payment_link_currency`, inak by 422 referencia ukradol 400
    // tvar). Triedy: 409 = konflikt so stavom knihy (slot dvojice obsadený,
    // prekročenie súčtu — DB `CHECK` nevie sčítať cez iné riadky, to je
    // práca brány, #3365), 404 = existencia referencie (`link`), 422 =
    // referencia existuje, ale nedáva zmysel voči knihe (mena — tá istá
    // trieda ako `expense_currency_mismatch`), 400 = tvar dopytu
    // (`payment_link_amount_positive` analógia `expense_amount_positive`,
    // `payment_link_currency`, `payment_link_trashed_on`). Existencia nôh a
    // rola používajú existujúce hlavičky (`txn_not_found`, `tx_trashed`,
    // `invoice_not_found`, `invoice_trashed`, `book_not_found`,
    // `not_manager`) — nové hlavičky pre ne nevznikajú.
    (
        "payment_link_overallocates_transaction",
        (StatusCode::CONFLICT, "payment_link_overallocates_transaction"),
    ),
    (
        "payment_link_overpays_invoice",
        (StatusCode::CONFLICT, "payment_link_overpays_invoice"),
    ),
    (
        "payment_link_currency_mismatch",
        (StatusCode::UNPROCESSABLE_ENTITY, "payment_link_currency_mismatch"),
    ),
    (
        "payment_link_trashed_on",
        (StatusCode::BAD_REQUEST, "payment_link_trashed_on"),
    ),
    (
        "payment_link_amount_positive",
        (StatusCode::BAD_REQUEST, "payment_link_amount_positive"),
    ),
    (
        "payment_link_exists",
        (StatusCode::CONFLICT, "payment_link_exists"),
    ),
    (
        "payment_link_not_found",
        (StatusCode::NOT_FOUND, "payment_link_not_found"),
    ),
    (
        "payment_link_currency",
        (StatusCode::BAD_REQUEST, "payment_link_currency"),
    ),
    // **WI 278 (F20.2/F20.6):** nastavenie knihy v `fin_setting`. Dve nové
    // hlavičky, obe na **konci** tabuľky — poradie je semantika (prvá
    // `contains` vyhráva), nový head sa nevkladá do stredu (D-126).
    // Audit tiene obojsmerne: `setting_key_unknown` ani
    // `reminder_days_invalid` nie sú podreťazec žiadnej existujúcej správy
    // a naopak žiadna skoršia hlavička nevystupuje v správach tohto rezu —
    // správa zásoby menuje len kľúče `expense_approval.*` a `reminder.*`
    // (žiaden z nich nie je hlavička), správa rozsahu menuje kľúč a hodnotu.
    // **Prečo len dve:** neplatná hodnota politiky výdavkov dostane
    // `expense_policy_invalid`, ktorý už v tabuľke je (CONFLICT — pinovaný
    // testom `wi267_neplatny_kluc_fin_setting_hlasny_expense_policy_invalid`);
    // tá istá hodnota je odmietnutá tým istým menom pri čítaní aj zápise
    // (D-37). `reminder_days_invalid` cez REST doteraz nikto nepočul —
    // upomienky nemajú REST routu — takže jej trieda sa definuje tu:
    // 400, tvar hodnoty v dopyte (súrodá s `budget_period`, `project_date`,
    // `invoice_date`). Asymetria s 409 `expense_policy_invalid` je zdedená,
    // nie zvolená: meniť ju znamená prepísať zmluvu WI 267.
    // `setting_key_unknown` je 400 ako `category_kind`/`project_kind`/
    // `invoice_kind` — hodnota poľa, ktorú modul nepozná. Nie je to
    // `unknown_field` (422): ten rieši *pole dopytu*, tento kľúč *nastavenia*.
    (
        "setting_key_unknown",
        (StatusCode::BAD_REQUEST, "setting_key_unknown"),
    ),
    (
        "reminder_days_invalid",
        (StatusCode::BAD_REQUEST, "reminder_days_invalid"),
    ),
    // **WI 339 (F18e rez 4):** zlúčenie príjemcu. Tri nové hlavičky, všetky
    // **na úplnom konci** (D-126: poradie je semantika, prvý `contains`
    // vyhráva; vloženie doprostred by mohlo ticho ukradnúť zápas položke,
    // ktorá bola predtým v poriadku).
    //
    // **Prečo práve tieto mená:** `reject()` berie **prvý** `contains`, a
    // nové hlavičky sú na konci — preto nesmú byť ani jedným podreťazcom
    // skoršej hlavičky, inak by skoršia mapa rozhodla o ich chybe. Name
    // `payee_merge_invoice_number` by obsahoval `invoice_number` (400,
    // WI 262) a 409 konflikt by padol ako 400 tvar dopytu. Preto
    // `payee_merge_number_conflict` a `payee_merge_field_conflict` —
    // navzájom sa neobsahujú a ani ich správy (slovenské, bez slova
    // „invoice“) neobsahujú žiadnu skoršiu hlavičku. Meria
    // `wi339_zlucenie_srazka_cisla_faktury_je_409_menovite`.
    //
    // Triedy statusov (D-126):
    // - `payee_merge_self` **422** — sémantický tvar dopytu (referencia
    //   existuje, ale operácia so sebou samou nedáva zmysel). Rovnaká
    //   trieda ako `category_and_split` (422) a tá istá hodnota, ktorú
    //   pre self-merge štítku ukazuje test `zlucenie_stitkov_presune_pouzitia`
    //   (tam bez menovitého kódu, tu s ním — to je pokrok, nie zmena triedy).
    // - `payee_merge_number_conflict` **409** — konflikt so **stavom
    //   knihy**: index `fin_invoice_number_received` (V17) by zrazil dve
    //   živé prijaté faktúry s tým istým číslom pri jednom odberateľovi.
    //   Nie 400: dopyt je tvarovo v poriadku, kniha je taká, že operáciu
    //   nevie aplikovať. Nie 422: nie je to nepoužiteľná referencia.
    // - `payee_merge_field_conflict` **409** — tá istá trieda, len kľúč
    //   `fin_field_value (book_id, field_id, entity_id)`.
    (
        "payee_merge_self",
        (StatusCode::UNPROCESSABLE_ENTITY, "payee_merge_self"),
    ),
    (
        "payee_merge_number_conflict",
        (StatusCode::CONFLICT, "payee_merge_number_conflict"),
    ),
    (
        "payee_merge_field_conflict",
        (StatusCode::CONFLICT, "payee_merge_field_conflict"),
    ),
    // **WI 349 (F18k rez 2A):** abeceda majetku (F18k). Hlavičky idú na
    // **koniec tabuľky** (D-126) — merané: žiadna existujúca správa
    // neobsahuje ani jednu z nich, takže vložením na koniec nikto nikomu
    // nič nekradne. `asset_account_not_found` tu nie je — je nad
    // `account_not_found` (pravidlo superreťazca, komentár pri nej).
    // Poradie vnútri bloku je semantika: `asset_update` **pred**
    // `value_minor`, lebo správa „asset_update: value_minor a anchor_on
    // patria spolu“ obsahuje obe a kódom je **operácia**, nie pole.
    // `not_manager` (:828) sedí na „not_manager: role X nesmie
    // asset_update“ skôr, než tento blok vôbec príde — rolové odmietnutie
    // si necháva svoj kód.
    // Triedy D-126: 409 konflikt so **stavom knihy** (`asset_exists`,
    // `asset_name_exists` — živý unikát `fin_asset_name_live`;
    // `asset_trashed` — rovnaká trieda ako `project_trashed`/`tx_trashed`),
    // 404 existencia riadku (`asset_not_found`), 422 **nepoužiteľná
    // referencia** (`asset_account_type`, `asset_currency_mismatch` —
    // účet existuje, ale na viazanie nie je použiteľný, trieda
    // `payee_inactive`/`category_trashed`) a 422 **sémantický tvar**
    // (`asset_update`, `asset_close_before_open`, `asset_anchor_before_open`,
    // `asset_anchor_after_close` — tvar dopytu, nie mechanické pole),
    // 400 tvar pola (`asset_type`, `value_minor`, `annual_rate`).
    (
        "asset_name_exists",
        (StatusCode::CONFLICT, "asset_name_exists"),
    ),
    ("asset_exists", (StatusCode::CONFLICT, "asset_exists")),
    ("asset_trashed", (StatusCode::CONFLICT, "asset_trashed")),
    ("asset_not_found", (StatusCode::NOT_FOUND, "asset_not_found")),
    (
        "asset_account_type",
        (StatusCode::UNPROCESSABLE_ENTITY, "asset_account_type"),
    ),
    (
        "asset_currency_mismatch",
        (StatusCode::UNPROCESSABLE_ENTITY, "asset_currency_mismatch"),
    ),
    (
        "asset_close_before_open",
        (StatusCode::UNPROCESSABLE_ENTITY, "asset_close_before_open"),
    ),
    (
        "asset_anchor_before_open",
        (StatusCode::UNPROCESSABLE_ENTITY, "asset_anchor_before_open"),
    ),
    (
        "asset_anchor_after_close",
        (StatusCode::UNPROCESSABLE_ENTITY, "asset_anchor_after_close"),
    ),
    (
        "asset_update",
        (StatusCode::UNPROCESSABLE_ENTITY, "asset_update"),
    ),
    ("asset_type", (StatusCode::BAD_REQUEST, "asset_type")),
    ("value_minor", (StatusCode::BAD_REQUEST, "value_minor")),
    ("annual_rate", (StatusCode::BAD_REQUEST, "annual_rate")),
    // **WI 353 (F18p slice 2):** neplatná retenčná hodnota v `fin_setting`
    // (kľúče `backup.keep_daily` / `backup.keep_weekly`). Úplný koniec
    // tabuľky (D-126: nový head sa vkladá na koniec, prvý `contains`
    // vyhráva). Audit tiene: `backup_retention_invalid` nie je podreťazec
    // žiadnej existujúcej správy a žiadna skoršia hlavička nevystupuje v
    // správach tohto rezu (správa menuje len kľúče `backup.*` a hodnotu).
    // Status 400 — súrodý s `reminder_days_invalid` (tvar hodnoty v dopyte).
    (
        "backup_retention_invalid",
        (StatusCode::BAD_REQUEST, "backup_retention_invalid"),
    ),
    // **WI 372 (časť a):** daňové údaje strán (IČO, DIČ, IČ DPH, IBAN) a
    // dátum dodania. Nové hlavičky idú **na úplný koniec** (D-126: vložená
    // doprostred môže ticho ukradnúť `contains` položke, ktorá bola predtým
    // v poriadku — meria `straz_reject_codes_neobsahuje_dvojity_head` a
    // `wi149_poradie_v_reject_codes`).
    //
    // **Kódy menujú pole, nie prepravcu:** `tax_*` používa príjemca
    // (`payee_create`/`payee_update`) aj nastavenie knihy
    // (`book_setting_set`, kľúče `book.*`) — posudzuje ich **tá istá**
    // funkcia (`finance::tax_data`), takže tá istá neplatná hodnota musí
    // dostať to isté meno. Druhý kód pre tú istú podmienku by bol druhá
    // pravda (D-127: doménový kód, nie cudzí; D-37: jedno pravidlo na jednom
    // mieste). Trieda: 400 = tvar dopytu (rovnaká voľba ako
    // `reminder_days_invalid` / `backup_retention_invalid` — hodnota je zlá,
    // nie konflikt so stavom knihy, a nie je to zákaz konania).
    //
    // **Žiadna kolízia s existujúcimi hlavičkami:** `tax_ico_invalid`,
    // `tax_dic_invalid`, `tax_ic_dph_invalid`, `tax_iban_invalid` nie sú
    // podslovom ani nadradencom žiadnej existujúcej hlavičky (existujúce
    // `invoice_tax` / `expense_currency_mismatch` zdieľajú len koreň „tax“,
    // nie celý reťazec) a naopak. `invoice_delivery_date` **neobsahuje**
    // `invoice_date` — po `invoice_` nasleduje `delivery` — preto ho skoršia
    // hlavička `invoice_date` nemôže ukradnúť, hoci je v tabuľke skôr.
    (
        "tax_ico_invalid",
        (StatusCode::BAD_REQUEST, "tax_ico_invalid"),
    ),
    (
        "tax_dic_invalid",
        (StatusCode::BAD_REQUEST, "tax_dic_invalid"),
    ),
    (
        "tax_ic_dph_invalid",
        (StatusCode::BAD_REQUEST, "tax_ic_dph_invalid"),
    ),
    (
        "tax_iban_invalid",
        (StatusCode::BAD_REQUEST, "tax_iban_invalid"),
    ),
    (
        "invoice_delivery_date",
        (StatusCode::BAD_REQUEST, "invoice_delivery_date"),
    ),
    // **WI 541 (F20-G):** kôš na transakcii odvodenenej z výdavku — konflikt
    // so stavom knihy (preplatenie sa ruší cez `expense_update`, nie zmazaním
    // pohybu). 409, nie 422: dopyt je zrozumiteľný, bráni mu väzba výdavku.
    // Head na konci tabuľky per D-126 (poradie = semantika).
    (
        "expense_txn_delete_guarded",
        (StatusCode::CONFLICT, "expense_txn_delete_guarded"),
    ),
    // **WI 572 (nález M1 z review !317):** brána pravidiel vysiela
    // `rule_not_found: pravidlo neexistuje` pri PUT/DELETE neexistujúceho
    // rule (`payee_rules.rs:283/:292`), ale hlavička v tabuľke chýbala —
    // `reject()` padal na generické 422 `rejected`. D-127: klient rozlišuje
    // odmietnutia podľa strojového kódu, nie prekladateľnej vety; súrodenci
    // všetky mapujú svoje not_found na 404 (`account_not_found`,
    // `txn_not_found`, `invoice_not_found`, …). Head na konci tabuľky per
    // D-126; audit kolízií: žiadna existujúca hlavička nie je podslovou
    // `rule_not_found` (hlavička `not_found` sama neexistuje) a
    // `rule_not_found` nie je podslovom žiadnej existujúcej správy. Meria
    // to `wi572_put_delete_neexistujuce_pravidlo_404_rule_not_found`
    // (integráčny test cez REST, nie len mapping).
    ("rule_not_found", (StatusCode::NOT_FOUND, "rule_not_found")),
];

pub(super) fn reject(e: &StoreError) -> ApiError {
    let msg = e.to_string();
    // **D-127 (#2235) → WI 316:** interné prefixy orezáva zdieľaný helper
    // `error_envelope::strip_internal_prefixes` — nie len `modul: ` z
    // `StoreError::ModuleFailure` (`store.rs:713`), ale celú rodinu
    // `Display` prefixov `StoreError` (`store.rs:673-677`: `SQLite: `,
    // `I/O: `, `nie je platná obálka: `, `index nesedí s obálkou: `).
    // Klient nesmie vidieť interný detail mapovania, a preto sa orezáva TU,
    // v mapovaní modulovej chyby, nie v handleroch. Fixtúry
    // `contracts/finance/error_*.json` sú byte-exact kópiou tejto obálky a
    // píše ich BE golden test — bez výnimiek.
    //
    // **WI 316 (N5): z helpera sa TU používa LEN orezanie interných prefixov
    // (`strip_internal_prefixes`, čo je `client_detail` s práznym kódom) —
    // NIE orezanie hlavičky kódu.** REJECT_CODES nižšie opiera mapovanie
    // o hlavičku textu (`invoice_amount: amount_minor musi byt cele cislo`,
    // `invoices.rs:234`) — prefix tu PRENÁŠA menovitý kód a MUSÍ zostať.
    // Importová rodina naopak kód menuje v poli `code`, preto tam sa hlavička
    // orezáva. Rozdiel 1× (transport) / ≥2× (duplicita) stráž
    // `wi316_straz_d127_všetky_fixtúrne_obálky`.
    let msg = error_envelope::strip_internal_prefixes(&msg);
    // **WI 328 (druhý koniec D-127):** orezanie prefixov nestačí. `reject()`
    // volá helper s prázdym kódom, takže v ňom schémová poistka
    // (`SCHEMA_FALLBACK`) neplatí — a `REJECT_CODES` neobsahuje
    // ani jednu UNIQUE/FK hlavičku. Surová veta SQLite by preto padla do
    // generického 422 `rejected` presne so textom uzla. `reject_detail`
    // chráni túto cestu a ponecháva hlavičku `{kod}: `, ktorú mapovanie
    // potrebuje (N5).
    let msg = error_envelope::reject_detail(&msg);
    for (head, (status, code)) in REJECT_CODES {
        if msg.contains(head) {
            return ApiError::coded(*status, msg.clone(), code);
        }
    }
    // neznáme zavrhnutie: 422, nie 500 — operáciu sme pochopili, len ju
    // stav knihy nepripúšťa. 500 by znamenalo, že zlyhal uzol.
    ApiError::coded(StatusCode::UNPROCESSABLE_ENTITY, msg, "rejected")
}

/// Zostaví `fin.op`, vloží ju do ledger kanála knihy a aplikuje projekciu —
/// **v jednej transakcii**. Vracia seq záznamu a `op_id`, aby si klient vedel
/// overit, že mu operáciu prijali (a pri opakovani, že ju nepoužili dvakrát).
///
/// **F18h rez 2 (WI 59):** generovanie náhodného `op_id` je jediná vec,
/// ktorú tento obal pridáva — samotná write-cesta je [`submit_core`].
/// Generovanie termínu plánu volá `submit_core` s **deterministickým**
/// `op_id` (idempotencia cez `fin_applied_op`), REST volá tento obal.
/// **Rovnaká write-cesta pre manuálnu aj generovanú transakciu** — karta
/// WI 59 zakazuje akúkoľvek špeciálnu vložku do `fin_*`.
pub(super) fn submit(
    st: &ModuleRouterState,
    book_id: &str,
    who: &Caller,
    op_type: &str,
    data: Value,
    expected_version: Option<i64>,
) -> Result<Value, ApiError> {
    let op_id = uuid_v4();
    // **F18g (WI 58):** limity rieši uzol (TOML + override) a podáva ich
    // bráne — rovnako ako WS v `ws.rs` (F17b). Brána nesmie čítať
    // konfiguráciu sama, inak by REST a WS mali rôzne stropy.
    let limits = {
        let store = lock(&st.store);
        st.modules.limits(&store, super::FIN_ID)
    };
    submit_core(
        &st.store,
        &limits,
        &who.account,
        book_id,
        op_type,
        data,
        expected_version,
        &op_id,
    )
}

/// **Jediná write-cesta operácie** (D-35/D-37): append + `parse_op` +
/// `gate_op` + `apply_op` v jednej SQLite transakcii. `op_id` prichádza
/// zvnútra — REST ho generuje (`uuid_v4`), generovanie plánu ho odvodzuje
/// deterministicky z `(plan_id, date)`. Cez toto volanie vedie každá
/// zápisová REST cesta modulu okrem transferu (ten má dva appendy,
/// [`submit_transfer`]).
// Osem argumentov = deväť polí operácie bez `ts` (to drží uzol): signature
// kopíruje `fin.op` zámerne — balenie do štruktúry by duplicovalo `FinOp`
// a skrylo, že REST telá mapujú na operáciu 1:1.
#[allow(clippy::too_many_arguments)]
pub fn submit_core(
    store: &crate::api::SharedStore,
    limits: &myhsn_core::modules::ModuleLimits,
    author_account: &[u8; 32],
    book_id: &str,
    op_type: &str,
    data: Value,
    expected_version: Option<i64>,
    op_id: &str,
) -> Result<Value, ApiError> {
    let mut store = lock(store);
    // `expected_version` je pole **operácie**, nie `data` — `parse_op` ho
    // číta na vrchole. Dať ho do `data` by znamenalo, že sa ticho ignoruje
    // a optimistická konkurencia by nebránila ničomu (túto chybu mal
    // prvý rez REST a chytil ju test).
    let mut op = json!({
        "op_id": op_id,
        "type": op_type,
        "book_id": book_id,
        "ts": now_secs() as i64,
        "by": to_hex(author_account),
        "data": data,
    });
    if let Some(v) = expected_version {
        op["expected_version"] = json!(v);
    }
    let op_json = op.to_string();
    let author = to_hex(author_account);

    let ack = store
        .transactional(|tx| {
            let ch = book_channel_id(tx, book_id)?
                .ok_or_else(|| sql_err("book_not_found: kniha neexistuje"))?;
            let env = Store::append_node_record_in(
                tx,
                &ch,
                &Payload::FinOp {
                    op: op_json.clone(),
                },
            )?;
            let parsed = parse_op(&op_json).map_err(|e| sql_err(e.reason))?;
            // **WI 422 (poznámka riaditeľa #4889):** `undo_of` nad
            // `budget_delete`/`plan_delete` sem nepatrí. WS ho odmietal v
            // `pre_append_check`, ale REST táto cesta `pre_append_check`
            // **nevolá** — volá len `gate_op` — a `validate_shape` kľúč
            // povoľuje (`budgets.rs` `BUDGET_DELETE_KEYS`, `plans.rs`
            // `PLAN_DELETE_KEYS`). Bez tejto stráže by REST telo zmazalo dedup
            // marker cudzej operácie a odomklo jej druhú aplikáciu. Pravidlo je
            // jedno pre oba kanály (D-37); davková kompenzácia (`undo_import`)
            // má vlastný append a týmito dvermi neprechádza, preto jej to nevadí.
            // Volá sa **pred** `gate_op`, aby odmietnutie nečítalo projekciu
            // zbytočne; zroluje aj appendnutý záznam, takže v logu nevznikne diera.
            super::reject_user_undo_of(&parsed, "rest").map_err(|e| sql_err(e.reason))?;
            // Stav a rola až tu — potrebujeme čítať projekciu. Zlyhanie zroluje
            // aj vložený záznam, takže odmietnutie nenechá v logu dieru (D-37).
            super::gate_op(tx, &parsed, &author, true, limits).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            // **WI 303 (D-174):** pohyb peňazí dovŕšeného schválenia je
            // operácia v logu, nie vedľajší účinok aplikácie. Vzor
            // [`submit_transfer`]: dva appendy a aplikácie v **jednej**
            // SQLite transakcii — zlyhanie ktorejkoľvek vráti späť obe.
            // `op_id` pohybu je derivovaný od `op_id` tohto schválenia
            // (`expenses::movement_op_id`), takže replay aj resend téhož
            // schválenia mapujú na tý istý pohyb a `fin_applied_op`
            // deduplikuje; sonda v `completing_movement_op` drží invariant
            // „maximálne jeden pohyb na výdavok, navždy".
            if parsed.op_type == "expense_approve" {
                if let Some(movement) = super::expenses::completing_movement_op(tx, &parsed)? {
                    let env2 = Store::append_node_record_in(
                        tx,
                        &ch,
                        &Payload::FinOp {
                            op: movement.clone(),
                        },
                    )?;
                    let parsed2 = parse_op(&movement).map_err(|e| sql_err(e.reason))?;
                    apply_op(tx, &parsed2, &env2.hash())?;
                }
            }
            Ok(json!({
                "op_id": op_id,
                // poradie z pečiatky uzla (D-25), nie od klienta
                "seq": env.stamp.node_seq,
                "record_hash": to_hex(env.hash().as_slice()),
            }))
        })
        .map_err(|e| reject(&e))?;
    Ok(ack)
}

/// **WI 90 (cross-book prevod):** atómová kompozícia — **dva** appendy
/// (zdrojový aj cieľový ledger kanál) a **jedna** aplikácia oboch nôh v
/// **jednej** SQLite transakcii.
///
/// **WI 441 (rez 1):** pri prevode v rámci **tej istej** knihy je cieľový
/// kanál totožný so zdrojovým — appenduje sa **jeden** záznam (druhý by
/// duplikoval operáciu v tom istom logu, AC 6) a aplikácia z neho píše obe
/// nohy. `to_seq` v ack je potom poradie tej istej položky (`seq == to_seq`)
/// — pravdivé tvrdenie, že cieľová noha stojí v kanáli cieľovej knihy.
///
/// Dva appendy nie sú dekorácia: `rebuild_projection` číta **len** kanál
/// danej knihy a mažie **len** jej riadky — keby cieľová noha nebola
/// appendnutá v kanáli cieľovej knihy, rebuild tejto knihy by ju stratil
/// (a naopak). Idempotencia: `fin_applied_op (op_id, record_hash)` +
/// `INSERT OR IGNORE` v aplikácii — tá istá operácia sa pri rebuildoch
/// aplikuje raz, bez dvojnásobných nôh.
///
/// Odmietnutie zroluje **oba** appendy: žiadna diera v poradí (D-37) a
/// žiadna čiastočná aplikácia — prevod je celé, alebo nič.
///
/// **WI 123 N2:** `expected_version` tu parameter **nie je**. Optimistická
/// konkurencia je kontrakt operácie, ktorá mení existujúci riadok; prevod
/// nový riadok zakladá (oba `tx_id` generuje uzol) a REST model
/// `NewTransfer` pole nemá — volanie ho teda nikdy neposlalo. Nečítaný
/// parameter by tvrdil, že prevod verziu kontroluje, čo nie je pravda
/// (D-74). Nové správanie kontraktu k tomu nedokresľujeme.
fn submit_transfer(
    st: &ModuleRouterState,
    book_id: &str,
    to_book_id: &str,
    who: &Caller,
    data: Value,
) -> Result<Value, ApiError> {
    let mut store = lock(&st.store);
    let op_id = uuid_v4();
    let op = json!({
        "op_id": op_id,
        "type": "txn_transfer",
        "book_id": book_id,
        "ts": now_secs() as i64,
        "by": to_hex(&who.account),
        "data": data,
    });
    let op_json = op.to_string();
    let author = to_hex(&who.account);
    // F18g: tá istá abeceda ako v `submit` — limity podáva uzol.
    let limits = st.modules.limits(&store, super::FIN_ID);

    let ack = store
        .transactional(|tx| {
            let ch_from = book_channel_id(tx, book_id)?
                .ok_or_else(|| sql_err("book_not_found: zdrojová kniha neexistuje"))?;
            let ch_to = book_channel_id(tx, to_book_id)?
                .ok_or_else(|| sql_err("book_not_found: cieľová kniha neexistuje"))?;
            // **dva appendy, jedna transakcia:** tá istá `fin.op` v oboch
            // ledger kanáloch — rebuild ktorejkoľvek z kníh ju musí nájsť.
            //
            // **WI 441 (rez 1, AC 6):** pri prevode v rámci jednej knihy
            // sú kanály totožné (`ch_from == ch_to`) a druhý append by
            // napísal tú istú operáciu do toho istého logu **dvakrát** —
            // kanál by o počte operácií klamal. Rozhoduje identita
            // kanála, nie porovnanie `book_id`: to kanál je log, z ktorého
            // sa rebuilduje. Jeden záznam stačí — `apply_txn_transfer` z
            // neho zapíše **obe** nohy (oba účty stoja v tejto knihe),
            // čo meria test `kanal_knihy_nesmie_obsahovat_tu_istu_operaciu_dvakrat`.
            let env = Store::append_node_record_in(
                tx,
                &ch_from,
                &Payload::FinOp {
                    op: op_json.clone(),
                },
            )?;
            let env_to = if ch_from == ch_to {
                None
            } else {
                Some(Store::append_node_record_in(
                    tx,
                    &ch_to,
                    &Payload::FinOp {
                        op: op_json.clone(),
                    },
                )?)
            };
            let parsed = parse_op(&op_json).map_err(|e| sql_err(e.reason))?;
            // Rola zdrojovej knihy, existencia oboch strán, **rola cieľovej
            // knihy**, zhoda mien, zámok oboch účtov, kolízie `tx_id` — všetko
            // v `gate_op`; zlyhanie zroluje oba appendy aj projekciu.
            super::gate_op(tx, &parsed, &author, true, &limits).map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            Ok(json!({
                "op_id": op_id,
                // poradie z pečiatky uzla (D-25), nie od klienta
                "seq": env.stamp.node_seq,
                // poradie záznamu v kanáli CIEĽOVEJ knihy — dôkaz druhého
                // appendu. **WI 441:** pri jednej knihe druhý append nie je
                // (kanály sú totožné) a `to_seq` je poradie tej istej
                // položky v tom istom kanáli — cieľová noha v ňom skutočne
                // stojí, číslo je pravdivé (`seq == to_seq`), nie klam.
                "to_seq": env_to.map_or(env.stamp.node_seq, |e| e.stamp.node_seq),
                "record_hash": to_hex(env.hash().as_slice()),
            }))
        })
        .map_err(|e| reject(&e))?;
    Ok(ack)
}

/// **WI 441 (rez 3, podmienka 2 rozhodnutia B) → WI 470:** atómový
/// kôš/obnova **páru** prevodu — vzor [`submit_transfer`]: **dva** appendy
/// `txn_delete` a **obe** brány aj **obe** aplikácie v **jednej** SQLite
/// transakcii. Rez 2 posielal obe operácie ako dve sekvenčné `submit()`
/// volania, každé vo vlastnej transakcii — ak druhý op zlyhal (D-43 zámok
/// partnerovho účta, súbežná zmena), prvá noha ostala v koši a druhá nie:
/// **napoly zmazaný pár**, ktorý podmienka 2 zakazuje (peniaze z ničoho).
/// Tu zlyhanie brány druhého opu roluje append aj aplikáciu prvého a REST
/// vráti chybu skôr, než je zmenená **hocijaká** noha.
///
/// **Kanál určuje kniha nohy, nie jedno meno:** pár v tej istej knihe
/// (`partner_book_id == book_id`, WI 441) posielal oba záznamy do
/// **tého istého** kanála `fin:<book_id>` — both legs stoja v tejto knihe
/// a `rebuild_projection` číta práve tento kanál (D-35). Cross-book pár
/// (WI 470) má nohy v dvoch knihách, preto append putuje do `fin:A` a
/// `fin:B` — rebuild ktorejkoľvek z kníh musí nájsť operáciu svojej nohy.
/// Idempotencia je per-operácia (`fin_applied_op (op_id, record_hash)`),
/// replay nenanesie žiadnu z nich dvakrát.
///
/// **Obe brány pred aplikáciou** držia aj druhú podmienku karty WI 470:
/// partnerov `op` nesie `book_id` partnerovej knihy, takže `gate_op`
/// (`accounts::gate`) kontroluje rolu volajúceho **v oboch knihách** tou
/// istou maticou ako WS (D-37). Chýbajúce právo v druhej knihe = celá
/// operácia zamietnutá existujúcim kódom brány (`not_member`, 403) a
/// nezapisuje sa **nič** — ani v knihe, kde právo je.
///
/// `data` / `partner_data` sú telá oboch `txn_delete` operácií: kôš necháva
/// `trashed_on` bez hodnoty (uzol dosadí dátum nohy), obnova posiela explicitné
/// `null` — `apply_txn_delete` rozlišuje práve týmito dvoma tvarmi.
fn submit_pair_delete(
    st: &ModuleRouterState,
    book_id: &str,
    partner_book_id: &str,
    who: &Caller,
    data: Value,
    partner_data: Value,
) -> Result<Value, ApiError> {
    let mut store = lock(&st.store);
    let op_id = uuid_v4();
    let partner_op_id = uuid_v4();
    let ts = now_secs() as i64;
    let op = json!({
        "op_id": op_id,
        "type": "txn_delete",
        "book_id": book_id,
        "ts": ts,
        "by": to_hex(&who.account),
        "data": data,
    });
    let partner_op = json!({
        "op_id": partner_op_id,
        "type": "txn_delete",
        "book_id": partner_book_id,
        "ts": ts,
        "by": to_hex(&who.account),
        "data": partner_data,
    });
    let op_json = op.to_string();
    let partner_json = partner_op.to_string();
    let author = to_hex(&who.account);
    // F18g: tá istá abeceda ako v `submit` — limity podáva uzol.
    let limits = st.modules.limits(&store, super::FIN_ID);

    let ack = store
        .transactional(|tx| {
            let ch = book_channel_id(tx, book_id)?
                .ok_or_else(|| sql_err("book_not_found: kniha neexistuje"))?;
            // Cross-book: kanál partnerovej nohy je kanál jej knihy. Pri
            // jednej knihe je totožný s `ch` — dva appendy do toho istého
            // logu, čo je presne semantika WI 441.
            let ch_partner = if partner_book_id == book_id {
                ch
            } else {
                book_channel_id(tx, partner_book_id)?
                    .ok_or_else(|| sql_err("book_not_found: kniha partnerovej nohy neexistuje"))?
            };
            // **dva appendy, jedna transakcia** — ani jedna noha nie je
            // zmenená, ak druhá operácia neprejde celou bránou.
            let env = Store::append_node_record_in(
                tx,
                &ch,
                &Payload::FinOp {
                    op: op_json.clone(),
                },
            )?;
            let env_partner = Store::append_node_record_in(
                tx,
                &ch_partner,
                &Payload::FinOp {
                    op: partner_json.clone(),
                },
            )?;
            let parsed = parse_op(&op_json).map_err(|e| sql_err(e.reason))?;
            let parsed_partner = parse_op(&partner_json).map_err(|e| sql_err(e.reason))?;
            // Tie isté stráže ako `submit_core` — pair cesta nesmie byť dvere,
            // ktoré ich obchádzajú (D-37).
            super::reject_user_undo_of(&parsed, "rest").map_err(|e| sql_err(e.reason))?;
            super::reject_user_undo_of(&parsed_partner, "rest")
                .map_err(|e| sql_err(e.reason))?;
            // **Obe brány pred aplikáciou ktorejkoľvek nohy:** partnerovo
            // `statement_locked` (D-43) tu zroluje aj append, aj aplikáciu
            // prvej operácie — klient dostane chybu a kniha je nedotknutá.
            // **WI 470:** partnerov op má `book_id` druhej knihy, takže tu
            // sedí aj rolovej check tej druhej knihy — bez práva v nej
            // nepadne ani noha prvej.
            super::gate_op(tx, &parsed, &author, true, &limits).map_err(|e| sql_err(e.reason))?;
            super::gate_op(tx, &parsed_partner, &author, true, &limits)
                .map_err(|e| sql_err(e.reason))?;
            apply_op(tx, &parsed, &env.hash())?;
            apply_op(tx, &parsed_partner, &env_partner.hash())?;
            Ok(json!({
                "op_id": op_id,
                // poradie z pečiatky uzla (D-25), nie od klienta
                "seq": env.stamp.node_seq,
                // poradie partnerovho záznamu v jeho kanáli — dôkaz druhého
                // appendu (pri jednej knihe je to druhý záznam v tom istom
                // logu; pri cross-book v logu druhej knihy, WI 470)
                "to_seq": env_partner.stamp.node_seq,
                "record_hash": to_hex(env.hash().as_slice()),
            }))
        })
        .map_err(|e| reject(&e))?;
    Ok(ack)
}

/// Účet tak, ako ho vidí klient: stĺpce projekcie plus **vypočítaný**
/// zostatok. Zostatok nie je stĺpec — keby bol, klient by ho mohol
/// napísať a D-35 by bol porušený.
/// MYHSN-78: parameter `basis` zdieľajú všetky troje dverí (zoznam účtov,
/// detail účtu, `/balance`) — jednu klávesovú hodnotu drží `accounts::Basis`,
/// nie tri rôzne `match`e, ktoré sa môžu rozísť. Prázdna hodnota je výchozí
/// základ; neznáma je 400 s kódom, nie tichý preklad.
///
/// Berie `Option<&str>`, nie celú `ListQuery`: handler zoznamu čiastočne
/// presúva polia `q` (`after_id.unwrap_or_default()`) a požiadavka na `&q`
/// by bola čiastočný move — požičanie jedného poľa je v poriadku.
fn basis_of(raw: Option<&str>) -> Result<accounts::Basis, ApiError> {
    match raw {
        None | Some("") => Ok(accounts::Basis::All),
        Some(raw) => accounts::Basis::parse(raw).ok_or_else(|| {
            ApiError::coded(
                StatusCode::BAD_REQUEST,
                format!(
                    "{} je len {}",
                    accounts::Basis::PARAM,
                    accounts::Basis::VALUES.join(" | ")
                ),
                "invalid_basis",
            )
        }),
    }
}

/// MYHSN-78: tri stavy filtra obľúbených. Absentná hodnota = **bez filtra**
/// (viaže sa NULL a SQL `?6 IS NULL OR favorite = ?6`), `1|true` = len
/// obľúbené, `0|false` = len neobľúbené. Iná hodnota je 400 s kódom:
/// `favorite=moje` by inak prešlo ako „bez filtra“ a klient by dostal viac
/// riadkov, než čakal — tichá expanzia zoznamu je horšia chyba než 400.
fn favorite_filter(raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match v.to_ascii_lowercase().as_str() {
        "1" | "true" => Ok(Some(1)),
        "0" | "false" => Ok(Some(0)),
        _ => Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "favorite je len 1 | 0 | true | false",
            "invalid_favorite",
        )),
    }
}

/// MYHSN-78: druhý rozmer — „s/bez budúcich". Budúca je v uzle položka **za
/// hranicou** `as_of` (doména má aj explicitný príznak, ten projekcia zatiaľ
/// neuchováva). `include_future=1` teda posunie hranicu na maximum. Bez
/// `as_of` je hranica maximum už teraz, preto parameter nič nemení — a nesmie
/// sa z neho stať „dnes", lebo uzol nepozná dnešok (D-35).
fn as_of_of(as_of: Option<&str>, include_future: bool) -> String {
    match (as_of, include_future) {
        (Some(d), false) => d.to_string(),
        _ => super::ALL_TIMES.to_string(),
    }
}

fn account_json(
    conn: &rusqlite::Connection,
    book_id: &str,
    id: &str,
    as_of: &str,
    basis: accounts::Basis,
) -> Value {
    // D-68: tieto dva hodnoty potrebujeme aj po uzávere (prevod sumy),
    // preto `mut` a priradenie vnútri.
    let mut scale_out = 2_i64;
    let mut credit_out: Option<String> = None;
    let mut acct: Value = conn
        .query_row(
            "SELECT account_id, name, type, status, currency, currency_scale, initial_balance, \
                    parent_id, credit_limit, lock_from, closed_on, trashed_on, position, version, \
                    favorite, icon, account_number, initial_date \
             FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            params![book_id, id],
            |r| {
                // D-68: peniaze sú na drôte VŽDY reťazec, nikdy JSON číslo.
                // Jednotku povie meno poľa — `_minor` je celé číslo v minor
                // jednotkách ako reťazec. V DB to ostáva INTEGER (STRICT
                // tabuľka), len sa to sem nesmie dostať ako číslo.
                // Škálu a surový text si vypýtam hneď; prevod sumy sa robí
                // až mimo rusqlite uzávery, lebo doménová chyba sa nedá
                // pretlačiť cez `?` do `rusqlite::Error`.
                let scale: i64 = r.get(5)?;
                let credit_raw: Option<String> = r.get(8)?;
                scale_out = scale;
                credit_out = credit_raw;
                Ok(json!({
                    "account_id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "type": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "currency": r.get::<_, String>(4)?,
                    "currency_scale": scale,
                    "initial_balance_minor": r.get::<_, i64>(6)?.to_string(),
                    "parent_id": r.get::<_, Option<String>>(7)?,
                    // D-68: `credit_limit` (hlavná jednotka) sa zjednotil na
                    // `credit_limit_minor`. Hodnotu dosadíme až po uzávere.
                    "credit_limit_minor": Value::Null,
                    "lock_from": r.get::<_, Option<String>>(9)?,
                    "closed_on": r.get::<_, Option<String>>(10)?,
                    "trashed_on": r.get::<_, Option<String>>(11)?,
                    "position": r.get::<_, i64>(12)?,
                    "version": r.get::<_, i64>(13)?,
                    // MYHSN-78: aditívne metadata. `favorite` ide na drôt ako
                    // boolean (D-68 zakazuje len **peniaze** ako JSON číslo —
                    // príznak je príznak), textové polia ako reťazec alebo
                    // null: „bez ikony“ je absencia, nie prázdny reťazec.
                    "favorite": r.get::<_, i64>(14)? != 0,
                    "icon": r.get::<_, Option<String>>(15)?,
                    "account_number": r.get::<_, Option<String>>(16)?,
                    "initial_date": r.get::<_, Option<String>>(17)?,
                }))
            },
        )
        .ok()
        .unwrap_or_else(|| json!({"account_id": id}));
    // D-68: `credit_limit` sa v DB drží ako text hlavnej jednotky
    // (`accounts.rs:831`), na drôt patrí `credit_limit_minor` v minor
    // jednotkách. Prevod je tu a nie v perzistencii, lebo zmena
    // perzistenčného formátu je migrácia a o tej rozhoduje riaditeľ
    // (nahlásené na WI 54). Neplatný text v DB znamená poškodené dáta:
    // ponecháme `null` a povieme to, tichý žiadny výstup nebude.
    if let Some(raw) = credit_out.as_deref() {
        // WI 332: chyba odtiaľto ide len do `tracing::warn!` (log), nie
        // klientovi — klient dostane `credit_limit_minor: null`. Menu tu
        // nedodávame: veta sa na log nevzťahuje a nevymýšľame falošnú.
        match accounts::amount_to_minor(raw, scale_out as u8, None) {
            Ok(v) => acct["credit_limit_minor"] = json!(v.to_string()),
            Err(e) => tracing::warn!(
                book_id,
                account_id = id,
                raw,
                error = e.reason,
                "credit_limit v DB nie je platná suma — credit_limit_minor je null"
            ),
        }
    }
    // jeden zdroj pravdy pre zostatok (aj endpoint `/balance` počíta to isté)
    match accounts::balance_total_on(conn, book_id, id, as_of, basis) {
        Ok(v) => {
            acct["balance_minor"] = json!(v.to_string());
            acct["balance_as_of"] = json!(as_of);
            // MYHSN-78: číslo bez základu je polovica informácie. Klient musí
            // vidieť, čo sa počítalo, inak si `reconciled` splete s `all`.
            acct["balance_basis"] = json!(basis.as_str());
        }
        Err(_) => {
            // účet neexistuje → žiadny zostatok; `get_account` to rozlíši
            // podľa chýbajúceho mena
        }
    }
    acct
}

fn txn_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "tx_id": r.get::<_, String>(0)?,
        "account_id": r.get::<_, String>(1)?,
        "date": r.get::<_, String>(2)?,
        // D-68: suma transakcie ide na drôt ako reťazec minor jednotiek.
        "amount_minor": r.get::<_, i64>(3)?.to_string(),
        "category_id": r.get::<_, Option<String>>(4)?,
        "payee_id": r.get::<_, Option<String>>(5)?,
        "note": r.get::<_, String>(6)?,
        "status": r.get::<_, String>(7)?,
        "trashed_on": r.get::<_, Option<String>>(8)?,
        "version": r.get::<_, i64>(9)?,
        // WI 116 (D-75): suma bez mierky je polovica informácie — FE si ju
        // nesmie hádať z mapy účtov (list má limit 500). `currency_scale`
        // je desatinná mierka účtu, rovnaká ako v `account_json`.
        "currency_scale": r.get::<_, i64>(10)?,
        // F18i rez 1 (WI 60): follow-up údaj (doc 1018 §2.4). Index 11 je
        // **pridaný za** `currency_scale` — poradie stĺpcov SELECTu je
        // viazané na indexy tu, preto nové pole nesmie vstúpiť doprostred.
        "followup": r.get::<_, Option<String>>(11)?,
    }))
}

// --- účty ------------------------------------------------------------------

/// `GET /m/finance/books/{b}/accounts` — keyset `(name, account_id)`.
pub async fn list_accounts(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ListQuery>,
    raw: RawQuery,
) -> Result<Json<Value>, ApiError> {
    // D-64: toto je routa, kde `after_date` nesie MENO — staré meno je
    // zrušené a hlási 400, nie tiché ignorovanie prvej strany.
    super::reject_retired_params(raw.0.as_deref(), &[("after_date", "after_name")])?;
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    // F18f rez 2: filter hodnôt platí v tomto reze len pre transakcie. Na
    // účtoch by tiché ignorovanie znamenalo, že klient dostane celú zbierku
    // a bude si myslieť, že filter prebehol.
    if q.fields.is_some() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "filter podľa hodnoty poľa platí v tomto reze len pre transakcie",
            "field_filter_unsupported",
        ));
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let after = q.after_name.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let trashed = truthy(&q.include_trashed);
    // Defekt A (review M1, pozn. 1221): prázdny `as_of` bol filter
    // `date <= ''`, pod ním nesedí žiadny dátum, `SUM()` je NULL a
    // zostatok by bol len z `initial_balance`. Zoznam by tak ukázal
    // iné číslo než `/balance` na tom istom účte. Default je ten istý
    // ako v `get_account` a `get_balance` — „bez obmedz dátumu“.
    let basis = basis_of(q.basis.as_deref())?;
    let as_of = as_of_of(q.as_of.as_deref(), truthy(&q.include_future));
    let with_balance = truthy(&q.with_balance);
    let favorite = favorite_filter(q.favorite.as_deref())?;
    let conn = store.read_conn();
    let mut stmt = conn
        .prepare(
            "SELECT account_id, name FROM fin_account \
             WHERE book_id = ?1 \
               AND (?4 = 1 OR trashed_on IS NULL) \
               AND (?2 = '' OR (name, account_id) > (?2, ?3)) \
               AND (?6 IS NULL OR favorite = ?6) \
             ORDER BY name, account_id LIMIT ?5",
        )
        .map_err(db_err)?;
    let pairs: Vec<(String, String)> = stmt
        .query_map(
            params![book_id, after, after_id, trashed as i64, limit, favorite],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)?;
    let items: Vec<Value> = pairs
        .iter()
        .map(|(id, _name)| {
            let mut v = account_json(conn, &book_id, id, &as_of, basis);
            if !with_balance {
                if let Some(o) = v.as_object_mut() {
                    o.remove("balance_minor");
                    o.remove("balance_as_of");
                }
            }
            v
        })
        .collect();
    Ok(Json(json!({"items": items, "count": items.len()})))
}

/// `POST /m/finance/books/{b}/accounts`
pub async fn create_account(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Json(req): Json<NewAccount>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "account_create")?;
    drop(store);
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("account_id".into(), json!(id));
    data.insert("name".into(), json!(req.name));
    data.insert("type".into(), json!(req.acct_type));
    data.insert("currency".into(), json!(req.currency));
    if let Some(v) = req.currency_scale {
        data.insert("currency_scale".into(), json!(v));
    }
    if let Some(v) = req.initial_balance {
        data.insert("initial_balance".into(), json!(v));
    }
    if let Some(v) = req.parent_id {
        data.insert("parent_id".into(), json!(v));
    }
    if let Some(v) = req.credit_limit {
        data.insert("credit_limit".into(), json!(v));
    }
    if let Some(v) = req.position {
        data.insert("position".into(), json!(v));
    }
    // MYHSN-78: aditívne metadata. Bez tohto by REST cesta vytvorila účet
    // bez ikony/čísla/obľúbenosti, hoci WS operácia ich prijíma — dve cesty
    // k jednej knihe sa rozídu ticho a až pri synchronizácii.
    if let Some(v) = req.favorite {
        data.insert("favorite".into(), json!(v));
    }
    for (k, v) in [
        ("icon", req.icon),
        ("account_number", req.account_number),
        ("initial_date", req.initial_date),
    ] {
        if let Some(v) = v {
            data.insert(k.into(), json!(v));
        }
    }
    let mut ack = submit(
        &st,
        &book_id,
        &who,
        "account_create",
        Value::Object(data),
        None,
    )?;
    // vráť aj id, ktorý uzol vygeneroval — inak klient operáciu potvrdí
    // a nevie, čoho sa týka (musel by si ju domýšľať z logu)
    ack["account_id"] = json!(id);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `GET /m/finance/books/{b}/accounts/{a}` — účet plus zostatok k `as_of`.
pub async fn get_account(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, acct_id)): Path<(String, String)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let basis = basis_of(q.basis.as_deref())?;
    let as_of = as_of_of(q.as_of.as_deref(), truthy(&q.include_future));
    let v = account_json(store.read_conn(), &book_id, &acct_id, &as_of, basis);
    if v.get("name").is_none() {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            MSG_ACCOUNT_NOT_FOUND,
            "account_not_found",
        ));
    }
    Ok(Json(v))
}

/// `PUT /m/finance/books/{b}/accounts/{a}`
pub async fn update_account(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, acct_id)): Path<(String, String)>,
    Json(req): Json<AccountUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "account_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("account_id".into(), json!(acct_id));
    if let Some(v) = req.name {
        data.insert("name".into(), json!(v));
    }
    for k in ["credit_limit", "lock_from", "closed_on", "parent_id"] {
        let v = match k {
            "credit_limit" => req.credit_limit.clone(),
            // kľúč na drôte je `lock_from`, lokálne meno poľa je `lock_date` (D-71)
            "lock_from" => req.lock_date.clone(),
            "closed_on" => req.closed_on.clone(),
            _ => req.parent_id.clone(),
        };
        if let Some(v) = v {
            data.insert(k.to_string(), v);
        }
    }
    if let Some(v) = req.position {
        data.insert("position".into(), json!(v));
    }
    // MYHSN-78: metadata. `null` sa mení na **prázdny reťazec**, lebo
    // aplikácia rozlišuje „pole nebolo prítomné“ od „vymazať“ práve týmto
    // reťazcom — `null` v dátach operácie by aplikácia prehliadla a klient
    // by dostal 200 so zachovanou hodnotou, čo je presne tá tichá lživosť,
    // ktorú D-64 zakazuje.
    if let Some(v) = req.favorite {
        data.insert("favorite".into(), v);
    }
    for (k, v) in [
        ("icon", req.icon),
        ("account_number", req.account_number),
        ("initial_date", req.initial_date),
    ] {
        if let Some(v) = v {
            data.insert(k.into(), if v.is_null() { json!("") } else { v });
        }
    }
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "account_update",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// `DELETE /m/finance/books/{b}/accounts/{a}?on=YYYY-MM-DD`
pub async fn trash_account(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, acct_id)): Path<(String, String)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "account_trash")?;
    drop(store);
    let mut data = Map::new();
    data.insert("account_id".into(), json!(acct_id));
    // Ucet nema vlastny datum, z ktoreho by uzol odvodil den kosa
    // (transakcia ho ma). REST ho teda doda — dnes v UTC — a ulozi ho
    // **do operacie**, nie do stavu casu: replay potom nedorastie.
    let on = q
        .expected_on()
        .unwrap_or_else(|| iso_from_secs(now_secs() as i64));
    data.insert("trashed_on".into(), json!(on));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "account_trash",
        Value::Object(data),
        None,
    )?))
}

/// Pravdivostná hodnota príznaku: `1`, `true`, `yes` (prázdne = nepravda).
/// Voľná funkcia, nie metóda: volá sa po partial move iných polí a
/// `&self` by bol nelegálny — toto viaže len to jedno pole.
pub(super) fn truthy(v: &Option<String>) -> bool {
    matches!(
        v.as_deref().map(str::to_ascii_lowercase).as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

impl ListQuery {
    /// `on` je dátum koša; prázdny nechávame na uzle, ten ho v operácii
    /// nastaví na dátum transakcie (nie na stave čas — replay by driftoval).
    pub(super) fn expected_on(&self) -> Option<String> {
        self.on.clone().filter(|s| !s.is_empty())
    }
}

/// `GET /m/finance/books/{b}/accounts/{a}/balance?as_of=&basis=all|reconciled&include_future=0|1`
///
/// MYHSN-78: štyri zostatky, jedny dvere. `as_of` je kalendárna hranica
/// **vrátane** (D-56), `basis=reconciled` počíta len položky odsúhlasené
/// výpisom a `include_future=1` prestrihne hranicu, takže počítadlo vidí aj
/// to, čo je za ňou. Bez parametrov je to presne staré správanie — aditívne,
/// kontrakt sa neprelomil a žiadny existujúci klient sa nesmie zachovať inak.
pub async fn get_balance(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, acct_id)): Path<(String, String)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let include_future = truthy(&q.include_future);
    let basis = basis_of(q.basis.as_deref())?;
    let as_of = as_of_of(q.as_of.as_deref(), include_future);
    // Defekt B (review M1, pozn. 1221): neexistujúci účet skončil
    // `500` plain-text bez kódu, lebo `balance_total` pri chýbajúcom
    // riadku prehodi `Query returned no rows`. Prísna cesta: každé
    // odmietnutie má kód a 500 je zakázané. Rovnaký kód ako
    // `get_account`, aby klient rozlišoval „neviem“ od „neexistuje“.
    let exists: bool = store
        .read_conn()
        .query_row(
            "SELECT 1 FROM fin_account WHERE book_id = ?1 AND account_id = ?2",
            rusqlite::params![book_id, acct_id],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !exists {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            MSG_ACCOUNT_NOT_FOUND,
            "account_not_found",
        ));
    }
    let total = accounts::balance_total_on(store.read_conn(), &book_id, &acct_id, &as_of, basis)
        .map_err(super::store_err)?;
    Ok(Json(json!({
        "account_id": acct_id,
        "as_of": as_of,
        // MYHSN-78: základ aj „zahŕňam budúce" patria do odpovede. Karta
        // rozlišuje štyri zostatky (aktuálny, odsúhlasený, k dátumu, s/bez
        // budúcich) a klient bez tohto pola nevie, ktorý z nich dostal.
        "basis": basis.as_str(),
        "include_future": include_future,
        "balance_minor": total.to_string(),
    })))
}

// --- transakcie ------------------------------------------------------------

/// `GET /m/finance/books/{b}/transactions` — **row-value keyset**
/// `(date, tx_id) < (?,?)`, najnovšie prvé. Karta merala OFFSET 40,4 ms a
/// naívny OR-form keyset 78,7 ms; row-value je 10,9 ms.
pub async fn list_transactions(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    // WI 65 rezu 2: predikáty (štítok, pole, rozsah, kategória) stavia
    // `txn_filter_sql` — **ten istý zdroj pravdy** ako report rezu 2.
    // Validácia dátumov, prehodeného rozsahu a neznámej kategórie je
    // vnútri; kódy chýb sa na oboch cestách nemôžu rozísť. `start = 8`:
    // statické parametre tejto cesty zaberajú 1..=7. Volá sa **skôr**, než
    // sa jednotlivé polia `q` presunú do premenných — `FilterParams`
    // `q` požičiava.
    let (frag, filter_vals) = txn_filter_sql(&store, &book_id, &FilterParams::from(&q), 8)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let after_date = q.after_date.unwrap_or_default();
    let after_id = q.after_id.unwrap_or_default();
    let account = q.account_id.unwrap_or_default();
    let trashed = truthy(&q.include_trashed);
    let sql = format!(
        "SELECT t.tx_id, t.account_id, t.date, t.amount, t.category_id, t.payee_id, t.note, \
                t.status, t.trashed_on, t.version, a.currency_scale, t.followup \
         FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 \
           AND (?6 = '' OR t.account_id = ?6) \
           AND (?7 = 1 OR t.trashed_on IS NULL) \
           AND (?2 = '' OR (t.date, t.tx_id) < (?2, ?3)) \
           {frag} \
         ORDER BY t.date DESC, t.tx_id DESC LIMIT ?4"
    );
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    // `trashed` musí žiť v premennej, nie ako dočasná hodnota v poli —
    // rusqlite požičiava hodnoty, nie expressie
    let trashed_i = trashed as i64;
    // WI 65: strop stránky. Teľo dopytu berie `limit + 1` riadkov — plus
    // jedna je horný odhad, podľa ktorého odpoved povie `has_more` bez
    // COUNT() nad celou množinou. Viac než `STROP` (500) riadkov odpoved
    // nikdy neobsahuje: stránka bez stropu je nedokončená funkcia.
    const STROP: i64 = 500;
    debug_assert!(limit <= STROP);
    let fetch = limit + 1;
    let mut bound: Vec<&dyn rusqlite::ToSql> = vec![
        &book_id,
        &after_date,
        &after_id,
        &fetch,
        &account,
        &account,
        &trashed_i,
    ];
    // WI 65 rezu 2: `filter_vals` idú presne v poradí väzieb `frag`
    // (štítky, polia, from, to, kategória) — poradie rozhoduje, lebo
    // rusqlite viaže po pozíciách.
    for v in &filter_vals {
        bound.push(v);
    }
    let rows = stmt.query_map(bound.as_slice(), txn_json).map_err(db_err)?;
    let mut items: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    let has_more = items.len() as i64 > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    Ok(Json(json!({
        "items": items,
        "count": items.len(),
        // WI 65: klient bez čítania dokumentácie vie, aký strop platí a či
        // nasleduje ďalšia stránka — horný odhad veľkosti odpovede.
        "limit": limit,
        "has_more": has_more,
    })))
}

/// `GET /m/finance/books/{b}/transactions/report` — WI 65 (F18n rezu 2):
/// **agregácia nad tou istou projekciou a rovnakými predikátmi** ako
/// zoznam (`txn_filter_sql`, D-09: trash von, pokiaľ klient nepovie
/// inak). Žiadna migrácia, žiadna nová tabuľka — SQL `GROUP BY` nad
/// filtrovanou množinou `fin_transaction JOIN fin_account`.
///
/// Peniaze (D-35/D-68): sčítava sa `SUM(t.amount)` v **i64 minor units**
/// a na drôt ide reťazec, nikdy JSON číslo; mierku nesie `currency_scale`
/// účtu, nikdy tichá `2`. Groupa je vždy `(rozmer, mena, scale)`:
/// minor units dvoch účtov s rôznou mierkou sa nedajú sčítať do jedného
/// čísla bez toho, aby to klamalo — preto mesiac s EUR a JPY účtom má
/// dve skupiny, nie jednu zmetku.
///
/// Strop a determinizmus: odpoveď má **strop počtu skupín**
/// (`STROP_SKUPIN`) a zoradenie je úplne deterministické (kľúč vzostupne,
/// NULL kategória naposledy, mena ako tie-break). Report **nepáginaje** —
/// žiadne `OFFSET`: agreguje celú množinu naraz. Ak skupín je viac než
/// strop, `truncated: true` hovorí, že súčet skupín **nie je** súčtom
/// množiny; klient nesmie súčet stránok zoznamu zamieňať s agregáciou
/// (meria test `wi65_report_strop_skupin_a_neslutitelna_agregacia`).
/// **WI 65 rez 3 (výkon):** rozmer reportu je uzatvorená tabuľka na **jednom**
/// mieste, nie vnútri handleru. Dôvod nie je estetický: bench
/// `tests/finance_wi65_perf.rs` musí merať **tú istú** SQL, akú púšťa handler.
/// Vlastná kópia SQL v benchi by merala niečo iné, než reálne beží — to je
/// klasický falošný dôkaz. `None` = neznámy rozmer, handler z toho urobí 400
/// `bad_group_by` (D-64: uzol si nesmie ticho vybrať rozmer).
pub fn report_dim(dim: &str) -> Option<(&'static str, &'static str)> {
    match dim {
        // mesiac = `YYYY-MM` z dátumu; zoradenie je lexikografické =
        // chronologické, lebo formát dátumu stráža zápis
        "month" => Some(("substr(t.date, 1, 7)", "gk ASC, a.currency ASC")),
        // **WI 66 (F18o):** rok = `YYYY` — aditívny rozmer tej istej
        // uzavretej tabuľky; report z WI 65 ho tým prijíma tiež (aditívne,
        // žiadny existujúci klient sa nesmie zachovať inak)
        "year" => Some(("substr(t.date, 1, 4)", "gk ASC, a.currency ASC")),
        // NULL kategória je skutočná groupa („bez kategórie“) — musí byť
        // viditeľná, nie ticho preč; ide naposledy, aby poradie bolo
        // deterministické aj pred NULL
        "category" => Some(("t.category_id", "(gk IS NULL) ASC, gk ASC, a.currency ASC")),
        "account" => Some(("t.account_id", "gk ASC, a.currency ASC")),
        // **WI 66:** príjemca — stĺpec projekcie (D-35: horúce polia sú
        // stĺpce, nie `json_extract`); NULL = „bez príjemcu“, ide naposledy
        // ako bez kategórie
        "payee" => Some(("t.payee_id", "(gk IS NULL) ASC, gk ASC, a.currency ASC")),
        _ => None,
    }
}

/// **WI 66 (F18o):** uzavretá metrická tabuľka report buildera. Metrika je
/// `(SQL fragment, výstupný alias, je-to-peniaze)` — tri veci naraz, lebo
/// alias aj forma drôtu musia sedieť navzájom: peniaze idú na drôt ako
/// reťazec minor units (D-68), `count` ako číslo. Všetky fragmenty sú
/// agregáty nad `t.amount` v **i64 minor units** (D-35) — sčítava SQL,
/// nie aplikácia, a zaokrúhľovanie sa tu vôbec nedeje. Nová metrika =
/// nový riadok tejto tabuľky; reťazec od klienta sa do SQL nedostane
/// (MF-6).
pub fn report_metric(m: &str) -> Option<(&'static str, &'static str, bool)> {
    match m {
        // COALESCE: SUM nad NULL `amount` by bol NULL — odpoveď s NULL
        // sumou by klient rozlišoval ťažko od chyby; 0 je pravdivá
        // hodnota prázdneho súčtu
        "sum_amount" => Some(("COALESCE(SUM(t.amount), 0)", "sum_amount_minor", true)),
        // `tx_count` je meno z reportu WI 65 — builder ho preberá, aby
        // prechod na buildera nezlomil klienta
        "count" => Some(("COUNT(*)", "tx_count", false)),
        // MIN/MAX nad neprázdnu groupou nikdy nie sú NULL (groupa vzniká
        // z riadkov); COALESCE by tu klamal, lebo 0 nie je neutrálna
        // hodnota minima
        "min_amount" => Some(("MIN(t.amount)", "min_amount_minor", true)),
        "max_amount" => Some(("MAX(t.amount)", "max_amount_minor", true)),
        _ => None,
    }
}

/// SQL reportu. **Verejné** preto, lebo bench meria presne toto. Zmeniť SQL
/// tu znamená zmeniť meraný čas — nie je to vnútorná záležitosť handleru.
///
/// **WI 469 bod 1 (rozhodnutie riaditeľa #5421, zrušenie vety „reporty:
/// nechať" z #5237):** report je agregát príjmov/výdavkov, a prevod nie je
/// príjem ani výdavok (#5097) — noha s **živou** väzbou `fin_transfer_link`
/// do množiny nepatrí. Predikát sa **neprepisuje** (D-37): ide o
/// `transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS`, alias transakcie je v oboch
/// dopytoch už `t`, takže fragment vsadá bez premenovania. `SUM` aj
/// `COUNT(*)` stoja v TOM ISTOM dopyte, takže počet nemôže sedieť k iným
/// riadkom ako suma (rovnaká disciplína ako `totals_sql`/`top_sql` v
/// `rest_dashboard.rs`, `project_aggregate`, `subtree_aggregate`).
///
/// **Hranica (podmienka 2 #5421):** filter `?2` (účet) tu zostáva — report
/// vie sčítať aj jeden účet — ale zostáva číslom príjmu/výdavku, nie
/// zoznamom pohybov. Zostatok účtu (`…/accounts/{a}/balance`,
/// `accounts::balance_total_on`) ani register (`GET …/transactions`) nohy
/// prevodu **nevylučujú**: tam ide o reálny pohyb peňazí na účte. Merané
/// testom `wi469_register_a_zostatok_nohe_prevodu_zahrnuju`.
pub fn report_sql(expr: &str, order: &str, frag: &str, lim: usize) -> String {
    format!(
        "SELECT {expr} AS gk, a.currency, a.currency_scale, \
                COALESCE(SUM(t.amount), 0) AS sum_minor, COUNT(*) AS tx_count \
         FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 \
           AND (?2 = '' OR t.account_id = ?2) \
           AND (?3 = 1 OR t.trashed_on IS NULL) \
           {nohy} \
           {frag} \
         GROUP BY gk, a.currency, a.currency_scale \
         ORDER BY {order} \
         LIMIT ?{lim}",
        lim = lim,
        nohy = super::transfer_link::EXCLUDE_LIVE_TRANSFER_LEGS
    )
}

pub async fn report_transactions(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    Query(q): Query<ReportQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    // Rozmer je uzatvorený zoznam: nevymenovaná hodnota má kód, uzol si
    // nesmie ticho vybrať (D-64).
    let dim = q.group_by.clone().unwrap_or_default();
    let (expr, order) = match report_dim(dim.as_str()) {
        Some(pair) => pair,
        None => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "`group_by` musí byť month | year | category | account | payee",
                "bad_group_by",
            ))
        }
    };
    // Predikáty **tentáž** ako pri zozname; statické parametre tejto
    // cesty zaberajú 1..=3 (kniha, účet, trash), dynamické začínajú na 4.
    let (frag, filter_vals) = txn_filter_sql(&store, &book_id, &FilterParams::from(&q), 4)?;
    let account = q.account_id.unwrap_or_default();
    let trashed_i = truthy(&q.include_trashed) as i64;
    // Strop počtu skupín: report bez stropu je nedokončená funkcia
    // (rovnaká logika ako strop stránky v reze 1). Teľo berie
    // `STROP_SKUPIN + 1` skupín — plus jedna je horný odhad, podľa
    // ktorého odpoved povie `truncated` bez COUNT() nad celou množinou.
    const STROP_SKUPIN: i64 = 200;
    let fetch = STROP_SKUPIN + 1;
    // `filter_vals` zaberajú ?4..?{3+n}; LIMIT je ďalšia voľná pozícia.
    let lim = 4 + filter_vals.len();
    let sql = report_sql(expr, order, &frag, lim);
    let mut stmt = store.read_conn().prepare(&sql).map_err(db_err)?;
    // ?1 kniha, ?2 účet (v SQL dvakrát, viaže sa raz), ?3 trash;
    // dynamické väzby idú od ?4 presne v poradí `frag`.
    let mut bound: Vec<&dyn rusqlite::ToSql> = vec![&book_id, &account, &trashed_i];
    for v in &filter_vals {
        bound.push(v);
    }
    bound.push(&fetch);
    let rows = stmt
        .query_map(bound.as_slice(), |r| {
            Ok(json!({
                // kľúč groupy: "YYYY-MM" | category_id (null = bez
                // kategórie) | account_id. Identifikátory, nie mená —
                // mená slovníkov sa dajú premenovať, kľúč reportu nie.
                "key": r.get::<_, Option<String>>(0)?,
                "currency": r.get::<_, String>(1)?,
                "currency_scale": r.get::<_, i64>(2)?,
                // D-68: minor units idú na drôt ako reťazec, nikdy číslo
                "amount_minor": r.get::<_, i64>(3)?.to_string(),
                "tx_count": r.get::<_, i64>(4)?,
            }))
        })
        .map_err(db_err)?;
    let mut groups: Vec<Value> = rows.collect::<Result<_, _>>().map_err(db_err)?;
    let truncated = groups.len() as i64 > STROP_SKUPIN;
    if truncated {
        groups.truncate(STROP_SKUPIN as usize);
    }
    // **WI 389 MR2:** aditívna opt-in sekcia `book_currency` (suma reportu v
    // base mene knihy). Vo výchozom stave (opt-in vypnutý) je `None` → odpoveď
    // je **bajt od bajtu** ako predtým; zapnutý opt-in **pridá** kľúč
    // `book_currency` a `groups` (per-mena skupiny) ostáva nedotknutý.
    // `as_of` = koniec reportového obdobia (`to` filter); bez `to` najnovší
    // dostupný kurz páru — voľba je zdokumentovaná v `report_book_currency_section`.
    let book_section = if truthy(&q.include_book_currency) {
        Some(report_book_currency_section(&store, &book_id, &groups, q.to.as_deref())?)
    } else {
        None
    };
    let mut body = json!({
        "group_by": dim,
        "groups": groups,
        "count": groups.len(),
        // WI 65: strop je súčasť odpovede, nie šepot v dokumentácii.
        // `truncated: true` = súčet skupín NIE JE súčtom celej množiny;
        // report sa nesmie pomiešať so súčtom stránok zoznamu.
        "limit": STROP_SKUPIN,
        "truncated": truncated,
    });
    if let Some(section) = book_section {
        body["book_currency"] = section;
    }
    Ok(Json(body))
}

/// **WI 389 MR2 — suma reportu v base mene knihy (aditívny opt-in sekcia
/// `book_currency`).** Pre každú per-mena skupinu reportu (i64 minor units)
/// prepočíta jej sumu do base meny knihy kurzami z `fin_book_rate_history`
/// (pár `<mena>/<base>`), sčíta presné súčiny a **zaokrúhli raz na finálnom
/// súčte** (navigátorová doktrína [`finance_dom::convert_group_to_base`],
/// navigator.rs 15–29: `Σ round(xᵢ) ≠ round(Σ xᵢ)`).
///
/// # Pevné body director-a #6783, ktoré tu platia
/// - **bod 4 — chýbajúci kurz nie je tichá 1.0:** skupina, pre ktorú sa k
///   páru **nenájde** kurz (≤ `as_of`), sa **vynechá** a zapíše do `excluded`
///   s párom a menovitým dôvodom (`book_rate_missing` / `book_rate_invalid`).
///   Súčet preto zahŕňa len prevoditeľné skupiny; `excluded` povie používateľovi
///   presne čo sa neprepočítalo a prečo (D-64: hlasné kódy, nie ticho).
/// - **bod 5 — zaokrúhlenie raz:** jediné zaokrúhlenie je na finálnom súčte
///   (`total_minor`), nie po skupinách; `converted` nesie vstupy (sumu, kurz,
///   dátum kurzu), nie medzivýsledky zaokrúhlenia.
///
/// # As-of dátum (voľba zdokumentovaná podľa zadania)
/// `as_of` = **koniec reportového obdobia** = filter `to`. Kurz páru sa berie
/// ako najnovší s `date <= as_of`. Ak klient neposlal `to`, obdobie nemá
/// hornú hranicu → berie sa **najnovší dostupný kurz** páru (`as_of = None`).
/// Odpoveď sama nesie použité `as_of` a dátum každého kurzu (`rate_date`),
/// takže voľba nie je tichá.
///
/// # Base mena skupiny
/// Skupina v base mene knihy nepotrebuje kurz — jej príspevok je presná suma
/// (identita `Decimal::ONE`, nie odhad chýbajúceho kurzu) a nikdy sa neocitne
/// v `excluded`.
fn report_book_currency_section(
    store: &Store,
    book_id: &str,
    groups: &[Value],
    as_of: Option<&str>,
) -> Result<Value, ApiError> {
    use finance_dom::{convert_group_to_base, rate_from_text, Currency, Decimal, Money};

    let conn = store.read_conn();
    let (base_cur, base_scale) =
        super::book_rates::book_base_currency(conn, book_id)
            .map_err(super::store_err)?
            .ok_or_else(|| ApiError::not_found("kniha neexistuje"))?;
    // Base mena ako doménový `Currency`: ISO kód preberá škálu z registra,
    // vlastná/krypto mena nesie deklarovanú škálu knihy (rovnaký vzor ako
    // `investments.rs`).
    let base = Currency::iso(&base_cur)
        .or_else(|| Currency::custom(&base_cur, base_scale as u8).ok())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("base_mena_knihy: menu {base_cur} nie je pouzitelna"),
            )
        })?;

    // Presné (nezaokrúhlené) súčiny do base meny — raz sa zaokrúhli dole.
    let mut parts: Vec<(i64, u8, Decimal)> = Vec::new();
    let mut converted: Vec<Value> = Vec::new();
    let mut excluded: Vec<Value> = Vec::new();
    let base_up = base_cur.to_ascii_uppercase();

    for g in groups {
        let key = g.get("key").cloned().unwrap_or(Value::Null);
        let cur = g
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let scale = g.get("currency_scale").and_then(Value::as_i64).unwrap_or(0);
        // D-68: suma je na drôte reťazec minor units — späť prečítať ako i64.
        let amount_minor = g
            .get("amount_minor")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let scale_u8 = scale as u8;
        let cur_up = cur.to_ascii_uppercase();

        if cur_up == base_up {
            // Base mena — identita je presná (nie odhad chýbajúceho kurzu).
            parts.push((amount_minor, scale_u8, Decimal::ONE));
            converted.push(json!({
                "key": key,
                "currency": cur,
                "currency_scale": scale,
                "amount_minor": amount_minor.to_string(),
                "rate": "1",
                "rate_date": Value::Null,
            }));
            continue;
        }

        // Cudzia mena — vyžaduje kurz páru `<mena>/<base>` k `as_of`.
        let pair = format!("{cur_up}/{base_up}");
        match super::book_rates::latest_rate_for_pair(conn, book_id, &pair, as_of)
            .map_err(super::store_err)?
        {
            Some((rate_text, rate_date)) => {
                let rate = match rate_from_text(&rate_text) {
                    Ok(r) => r,
                    Err(_) => {
                        // Kurz nie je kanonický TEXT — explicitné označenie,
                        // nikdy tichý prepočet (D-64; #6783 bod 4).
                        excluded.push(json!({
                            "key": key,
                            "currency": cur,
                            "currency_scale": scale,
                            "amount_minor": amount_minor.to_string(),
                            "pair": pair,
                            "reason": "book_rate_invalid",
                        }));
                        continue;
                    }
                };
                parts.push((amount_minor, scale_u8, rate));
                converted.push(json!({
                    "key": key,
                    "currency": cur,
                    "currency_scale": scale,
                    "amount_minor": amount_minor.to_string(),
                    "rate": rate_text,
                    "rate_date": rate_date,
                }));
            }
            None => {
                // #6783 bod 4: chýbajúci kurz = explicitné označenie, nikdy
                // tichá 1.0. Skupina mimo súčtu a do `excluded` s dôvodom.
                excluded.push(json!({
                    "key": key,
                    "currency": cur,
                    "currency_scale": scale,
                    "amount_minor": amount_minor.to_string(),
                    "pair": pair,
                    "reason": "book_rate_missing",
                }));
            }
        }
    }

    // Jediné zaokrúhlenie — na finálnom súčte (half-away-from-zero na škálu
    // base meny). Prázdne parts = nič sa neprepočítalo → súčet 0 (prázdny
    // `converted` a plný `excluded` toto vysvetlia).
    let total = if parts.is_empty() {
        Money::zero(base.clone())
    } else {
        convert_group_to_base(&parts, &base).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("book_currency_prevod: {e}"),
            )
        })?
    };

    Ok(json!({
        "currency": base_cur,
        "currency_scale": base_scale,
        "as_of": as_of,
        "rate_source": "fin_book_rate_history",
        "total_minor": total.amount_minor.to_string(),
        "converted": converted,
        "excluded": excluded,
    }))
}

/// Riadky rozdelenia transakcie pre výstup (F18d rez 2, MYHSN-79).
///
/// D-68: suma riadka ide na drôt ako **reťazec** minor units, nikdy JSON
/// číslo — rovnaké pravidlo ako u `amount_minor` transakcie. Poradie je
/// `seq`, teda definícia z `splits::checksum_feed`; bez neho by detail
/// sľuboval poradie, ktoré log nenesie.
fn splits_json(
    conn: &rusqlite::Connection,
    book_id: &str,
    tx_id: &str,
) -> Result<Vec<Value>, ApiError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT split_id, seq, amount, category_id, payee_id, note \
             FROM fin_tx_split WHERE book_id = ?1 AND tx_id = ?2 ORDER BY seq",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![book_id, tx_id], |r| {
            Ok(json!({
                "split_id": r.get::<_, String>(0)?,
                "seq": r.get::<_, i64>(1)?,
                "amount_minor": r.get::<_, i64>(2)?.to_string(),
                "category_id": r.get::<_, Option<String>>(3)?,
                "payee_id": r.get::<_, Option<String>>(4)?,
                "note": r.get::<_, String>(5)?,
            }))
        })
        .map_err(db_err)?;
    rows.collect::<Result<_, _>>().map_err(db_err)
}

/// Dopĺňa riadkom splitu `split_id`, ak ho klient neposlal.
///
/// Uzol generuje identity (`account_id`, `tx_id`) — a split nie je výnimka:
/// klient, ktorý neposlal id, ich dostane UUID a vidí ich v `GET …/{t}`.
/// Id, ktoré klient **poslal**, sa rešpektuje (deterministický replay a
/// F18e viaže štítok na konkrétny riadok); tvar stráži `validate_splits_shape`
/// — tu sa iba dopĺňa, nevaliduje (D-37: jedna validácia).
fn ensure_split_ids(rows: &mut Value) {
    if let Some(list) = rows.as_array_mut() {
        for row in list.iter_mut() {
            if let Some(obj) = row.as_object_mut() {
                if obj.get("split_id").is_none_or(Value::is_null) {
                    obj.insert("split_id".into(), json!(uuid_v4()));
                }
            }
        }
    }
}

/// `GET /m/finance/books/{b}/transactions/{t}` — transakcia **vrátane
/// riadkov rozdelenia** (F18d rez 2). Zoznam úmyselne splity neobsahuje:
/// keyset stránkovanie číta jednu tabuľku a N+1 dotazov na split by z
/// 10,9 ms listu robilo stovku. Detail je miesto, kde split patrí na drôt.
pub async fn get_txn(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    super::require_member(&store, &book_id, &who.account)?;
    let trashed = truthy(&q.include_trashed) as i64;
    let conn = store.read_conn();
    let mut txn = match conn.query_row(
        "SELECT t.tx_id, t.account_id, t.date, t.amount, t.category_id, t.payee_id, t.note, \
                t.status, t.trashed_on, t.version, a.currency_scale, t.followup \
         FROM fin_transaction t \
         JOIN fin_account a ON a.book_id = t.book_id AND a.account_id = t.account_id \
         WHERE t.book_id = ?1 AND t.tx_id = ?2 \
           AND (?3 = 1 OR t.trashed_on IS NULL)",
        params![book_id, tx_id, trashed],
        txn_json,
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            return Err(ApiError::coded(
                StatusCode::NOT_FOUND,
                "transakcia neexistuje",
                "txn_not_found",
            ));
        }
        Err(e) => return Err(db_err(e)),
    };
    txn["splits"] = json!(splits_json(conn, &book_id, &tx_id)?);
    // WI 115: štítky patria do detailu — komentár `rest_tags::tags_of` to
    // sľubuje a kontrakt `transaction_detail.json` pole `tags` od tejto vlny
    // má (D-74: komentár nesmie tvrdiť niečo, čo kód nerobí).
    txn["tags"] = json!(rest_tags::tags_of(&store, &book_id, &tx_id)?);
    Ok(Json(txn))
}

/// `POST /m/finance/books/{b}/transactions`
///
/// `CodedJson` (nie `Json`): neznámy kľúč v tele musí mať strojový kód
/// `unknown_field`, nie axumovo plain-textové 422 bez kódu — WI 149.
pub async fn create_txn(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<NewTxn>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "txn_create")?;
    drop(store);
    let id = uuid_v4();
    let mut data = Map::new();
    data.insert("tx_id".into(), json!(id));
    data.insert("account_id".into(), json!(req.account_id));
    data.insert("date".into(), json!(req.date));
    data.insert("amount".into(), json!(req.amount));
    if let Some(v) = req.category_id {
        data.insert("category_id".into(), json!(v));
    }
    if let Some(v) = req.payee_id {
        data.insert("payee_id".into(), json!(v));
    }
    // **WI 265 (F20.3):** projekt len prenesieme — tvar a existenciu
    // stráži `validate_shape`/`gate` (D-37).
    if let Some(v) = req.project_id {
        data.insert("project_id".into(), json!(v));
    }
    if let Some(v) = req.note {
        data.insert("note".into(), json!(v));
    }
    if let Some(v) = req.status {
        data.insert("status".into(), json!(v));
    }
    // F18i rez 1 (WI 60): follow-up vkladáme do `data` len keď prišiel —
    // absencia nie je vymazanie (D-64) a tvar stráže `validate_shape`.
    if let Some(v) = req.followup {
        data.insert("followup".into(), json!(v));
    }
    // F18d rez 2: `splits` putujeme do `data` bez vlastnej validácie —
    // tvar rieši `validate_splits_shape` (cez `parse_op`, teda WS aj REST
    // tou istou cestou, D-37) a účetné uzatvorenie rieši `gate`.
    if let Some(mut v) = req.splits {
        ensure_split_ids(&mut v);
        data.insert("splits".into(), v);
    }
    let mut ack = submit(&st, &book_id, &who, "txn_create", Value::Object(data), None)?;
    ack["tx_id"] = json!(id);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `POST /m/finance/books/{b}/transfers` — **WI 90 (cross-book prevod).**
/// `b` je zdrojová kniha; cieľová kniha a cieľový účet sú v tele. Karta
/// vyžaduje tri invarianty a tento handler ich drží všetky tri:
/// 1. **dve oprávnenia** — `require_action` pre zdrojovú **aj** cieľovú
///    knihu. Bez druhej kontroly by prevod zapisoval do knihy, kde autor
///    nemá právo — to je nález, nie detail. (Rovnaká matica sa kontroluje
///    znova vnútri transakcie v `gate`, takže invariant drží aj pri
///    priamom volaní brány.)
/// 2. **dve nohy** — `submit_transfer` appenduje tú istú `fin.op` do oboch
///    ledger kanálov a aplikuje obe nohy v jednej transakcii.
/// 3. **zhoda mien** — rozhoduje `gate` na úrovni účtov (`rate_unavailable`).
///
/// **WI 162 (karta, bod 4):** telo je na `CodedJson`, nie na `Json`.
/// `NewTransfer` má `deny_unknown_fields` od WI 90, ale na `Json` znamenalo,
/// že neznámy kľúč odpovedal **422 `text/plain` bez kľúča `code`** (axum 0.8
/// rejection) — klient bez strojového kódu. **Zmerané pred zmenou:** status
/// 422, telo presne
/// `Failed to deserialize the JSON body into the target type: amounte: unknown field \`amounte\`, expected one of \`account_id\`, \`to_book_id\`, … at line 1 column 79`.
/// `CodedJson` (WI 149) obalí ten istý rejection do `{"error","code"}` s
/// kódom `unknown_field`; status ani text sa nemenia. Meria to test
/// `wi162_prevod_neznamy_kluc_422_s_kodom_unknown_field` a fixtúra
/// `contracts/finance/requests/transfer_unknown_key.json` (D-69).
pub async fn create_transfer(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<NewTransfer>,
) -> Result<impl IntoResponse, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "txn_transfer")?;
    require_action(&store, &req.to_book_id, &who, "txn_transfer")?;
    // **WI 175 (rozhodnutie 1966 na karte):** mierky oboch nôh idú do
    // operácie, aby bola **samostatne obnoviteľná** — zrkadlená noha v kanáli
    // cieľovej knihy nemá v obnovenej databáze zdrojový účet, a bez mierky
    // v operácii sa jej suma nedá vypočítať (D-35: apply nečíta knižnicu
    // mien). Píšeme ich z účtov, ktoré sú v projekcii práve teraz; mierka
    // účtu je nemenná (D-35), takže sa hodnoty v operácii nemôžu rozísť s
    // účtom.
    //
    // Kľúče píše **uzol**, nie klient: `NewTransfer` má `deny_unknown_fields`
    // a WS `txn_transfer` je odmietnutá hlasným `transfer_ws_unsupported`,
    // takže žiadna dverová cesta neponúkne vlastnú mierku. Mierku vynecháme
    // len ak účet v projekcii nie je — taký prevod odmietne brána
    // (`account_not_found`) a operácia sa nikdy neappendne. Každá **prijatá**
    // `txn_transfer` teda obe kľúče nesie jednotne, single-book aj cross-book,
    // s kurzom aj bez (rozhodnutie: uniformita, žiadna vetva).
    let (scale_from, scale_to) = {
        let conn = store.read_conn();
        (
            accounts::account_scale_opt(conn, &book_id, &req.account_id).map_err(|e| reject(&e))?,
            accounts::account_scale_opt(conn, &req.to_book_id, &req.to_account_id)
                .map_err(|e| reject(&e))?,
        )
    };
    drop(store);
    // `tx_id` oboch nôh generuje uzol (rovnako ako pri `create_txn`):
    // kľúče projekcie pozná uzol, nie klient. Dve rôzne UUID sa pri
    // rebuildoch z dvoch kanálov nezrazia.
    let tx_from = uuid_v4();
    let tx_to = uuid_v4();
    let mut data = Map::new();
    data.insert("tx_id_from".into(), json!(tx_from));
    data.insert("tx_id_to".into(), json!(tx_to));
    data.insert("account_id".into(), json!(req.account_id));
    data.insert("to_book_id".into(), json!(req.to_book_id));
    data.insert("to_account_id".into(), json!(req.to_account_id));
    data.insert("date".into(), json!(req.date));
    data.insert("amount".into(), json!(req.amount));
    if let Some(v) = req.note {
        data.insert("note".into(), json!(v));
    }
    if let Some(v) = req.status {
        data.insert("status".into(), json!(v));
    }
    // **WI 90 F18 FX (rez 1):** kurz putujeme do `data` bez vlastnej validácie
    // — tvar rieši `validate_shape` (cez `parse_op`, teda WS aj REST tou
    // istou cestou, D-37) a smer/mená rieši `gate`. Handler pri tom
    // **nehodnotí** hodnotu kurzu: to, čo tvrdí klient, je to, čo sa aplikuje.
    if let Some(v) = req.fx_rate {
        data.insert("fx_rate".into(), json!(v));
    }
    if let Some(v) = req.fx_pair {
        data.insert("fx_pair".into(), json!(v));
    }
    // **WI 175:** mierky nôh (čítané vyššie, ešte pred appendom).
    if let Some(s) = scale_from {
        data.insert("scale_from".into(), json!(s));
    }
    if let Some(s) = scale_to {
        data.insert("scale_to".into(), json!(s));
    }
    let mut ack = submit_transfer(&st, &book_id, &req.to_book_id, &who, Value::Object(data))?;
    ack["tx_id_from"] = json!(tx_from);
    ack["tx_id_to"] = json!(tx_to);
    Ok((StatusCode::CREATED, Json(ack)))
}

/// `PUT /m/finance/books/{b}/transactions/{t}`
///
/// `CodedJson` (nie `Json`): neznámy kľúč v tele musí mať strojový kód
/// `unknown_field`, nie axumovo plain-textové 422 bez kódu — WI 149.
pub async fn update_txn(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
    CodedJson(req): CodedJson<TxnUpdate>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "txn_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("tx_id".into(), json!(tx_id));
    // **WI 149:** `account_id` sa sem vkladá **len** preto, aby ho
    // `validate_shape` odmietol menovaným kódom `account_immutable`.
    // Bez neho by `deny_unknown_fields` urobil z `account_id` neznámy
    // kľúč a odpoveď by bola slabšia ako dnes. Žiadny zápis toto pole
    // nečíta — transakciu nemožno presunúť medzi účtami (iný rez).
    if let Some(v) = req.account_id.clone() {
        data.insert("account_id".into(), v);
    }
    for k in ["date", "amount", "note", "status"] {
        let v = match k {
            "date" => req.date.clone().map(|v| json!(v)),
            "amount" => req.amount.clone().map(|v| json!(v)),
            "note" => req.note.clone().map(|v| json!(v)),
            _ => req.status.clone().map(|v| json!(v)),
        };
        if let Some(v) = v {
            data.insert(k.to_string(), v);
        }
    }
    for k in ["category_id", "payee_id", "project_id", "followup"] {
        let v = match k {
            "category_id" => req.category_id.clone(),
            "payee_id" => req.payee_id.clone(),
            // **WI 265 (F20.3):** projekt je `present_or_null` — `null`
            // vymaže väzbu, absencia nemení (D-64).
            "project_id" => req.project_id.clone(),
            // F18i rez 1 (WI 60): follow-up je `present_or_null` — `null`
            // sa nesmie zahodiť (D-64), handler len prenesie prítomnosť
            // hodnoty a `apply_txn_update` už mapuje `null` na SQL NULL.
            _ => req.followup.clone(),
        };
        // **WI 124:** `null` sa nesmie zahodiť. `Option<Value>` síce rozlíši
        // prítomnosť pola od absencie, ale `if let Some(v)` z toho urobí to
        // isté — klient, kto pošle `{"payee_id": null}`, by dostal 200 so
        // **zachovanou** hodnotou. To je presne tichá lživosť, ktorú D-64
        // zakazuje (absencia = nemeniť, null = vymazať). `apply_txn_update`
        // už `null` mapuje na SQL `NULL` a brána ho berie ako „bez
        // príjemcu" (`opt_uuid` → None), takže stačí hodnotu preniesť.
        if let Some(v) = v {
            data.insert(k.to_string(), json!(v));
        }
    }
    // F18d rez 2: `splits` prítomný = nahradenie (aj `[]` = zrušenie),
    // pole chýba = splitov sa operácia netýka. Rozlíšenie je na `gate`
    // (`has_splits`), REST len prenesie prítomnosť poľa — nie hodnotu.
    if let Some(mut v) = req.splits {
        ensure_split_ids(&mut v);
        data.insert("splits".into(), v);
    }
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "txn_update",
        Value::Object(data),
        req.expected_version,
    )?))
}

/// `POST /m/finance/books/{b}/transactions/reconcile` — **F18i rez 2 (WI 60):**
/// REST dvere pre hromadné odsúhlasenie (doc 1018 §2.9). Operácia
/// `txn_reconcile` existovala od rezu 1 na WS aj v logu; táto karta pridáva
/// len HTTP dvere, ktoré ju **neprepisujú** — handler prenesie dva kľúče a
/// zvyšok ide tou istou cestou ako na WS (D-37: tvar stráž `validate_shape`,
/// stav a rola `gate`, zápis `apply_op`).
///
/// **Rozhodnutie manažéra (WI 60, dokumentované aj v MR):** oprávnenie
/// strážime akciou `txn_update`, nie novou akciou `txn_reconcile`. Dôvody:
/// 1. odsúhlasenie je **hromadná zmena stavu tých istých riadkov** ako
///    jednotlivá zmena transakcie — žiadna nová právomoc sa nevynára;
/// 2. matica rolí (`finance::role_allows`) stavia `txn_update` aj
///    `txn_reconcile` na ten istý riadok (`owner | manager | accountant |
///    member`, Čitateľ nie — doc 1018 §4, Účtovník odsúhlasovať **smie**),
///    a ani jedna akcia nie je v `accounts::MANAGE_OP_TYPES`, takže obe vedia
///    ten istý kód `not_member`. Nová akcia by preto v odmietnutí **nezmenila
///    nič** — len by pridala druhú kópiu toho istého pravidla, kto sa musí
///    presadzovať (D-37: jedno miesto, kde sa rozhoduje).
///
/// **`expected_version` — otvorená otázka riaditeľovi, deklarovaná v MR:**
/// obálka `fin.op` pole sparuje (`parse_op_in`: obálka a `data` proti sebe,
/// rozdiel = 422 `expected_version_conflict`), ale pre túto operáciu sa
/// efektívna verzia **nikde neporovnáva** — brána overuje existenciu položky,
/// kôš a zámok D-43, nie verziu riadka. Posielame `None`: model pole nemá a
/// posielať hodnotu, ktorú nik nečíta, by bolo klamanie kontraktu (D-74,
/// precedent `submit_transfer` — WI 123 N2). Rozhodne inak, doplní sa pole do
/// DTO a `Some(…)` bez zmeny čohokoľvek iného.
pub async fn reconcile_txn(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path(book_id): Path<String>,
    CodedJson(req): CodedJson<ReconcileTxns>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    // `txn_update`, nie `txn_reconcile` — pozri odsek **Rozhodnutie manažéra**
    // v dokumentácii vyššie (a MR). Zmena na `txn_reconcile` by bola
    // dekorácia: role_allows ich má na tom istom riadku.
    require_action(&store, &book_id, &who, "txn_update")?;
    drop(store);
    let mut data = Map::new();
    data.insert("tx_ids".into(), json!(req.tx_ids));
    data.insert("status".into(), json!(req.status));
    Ok(Json(submit(
        &st,
        &book_id,
        &who,
        "txn_reconcile",
        Value::Object(data),
        None,
    )?))
}

/// **WI 441 (rez 2, prekážka 3): partnerova noha prevodu v tej istej knihe.**
///
/// Kôš nohy je kôš **páru** aj na projekcii. `apply_txn_delete` (WI 443)
/// sadá `trashed_on` na oba riadky `fin_transfer_link` naraz, ale
/// partnerov `fin_transaction` riadok písaný tým istým kanálom zostával
/// živý — a keďže väzbový pár je v koši, predikát
/// `EXCLUDE_LIVE_TRANSFER_LEGS` (transfer nie je príjem ani výdavok) nohu
/// **nepočítal ako nohu prevodu, ale ako bežný pohyb**: fantómny
/// príjem/výdavok v knihe a zostatok o sumu prevodu vyššie. Karta to
/// zakazuje: `txn_delete` má zrušiť **obe** nohy, nie len jednu.
///
/// Reprezentácia je tá istá ako pri importe DELETEDTIME prevodu —
/// `mmex_import` emituje `txn_delete` pre **obe** nohy davky
/// (`mmex_import.rs`, `for t in [tx_from, tx_to]`), takže druhý
/// `txn_delete` za partnera ide tou istou dverou (`submit`) a log aj
/// replay zostávajú pravdivé (D-35: aplikácia sa nemení, log hovorí,
/// čo sa stalo).
///
/// **Cross-book partner tu nie je:** jeho projekciu píše kanál druhej
/// knihy (WI 90) a tá istá karta ju zámerne ponecháva živú — partnerovu
/// nohu mazať len jej vlastnou operáciou v jej knihe. Existencia
/// partnerovho riadku pod tou istou `book_id` je teda súčasťou pravidla,
/// nie detail implementácie.
///
/// Vracia `(tx_id partnera, jeho trashed_on)` — `None`, ak noha väzbu
/// nemá alebo partner stojí v inej knihe.
fn same_book_transfer_partner(
    store: &Store,
    book_id: &str,
    tx_id: &str,
) -> Option<(String, Option<String>)> {
    let conn = store.read_conn();
    let other: String = conn
        .query_row(
            "SELECT other_tx_id FROM fin_transfer_link WHERE book_id = ?1 AND tx_id = ?2",
            params![book_id, tx_id],
            |r| r.get(0),
        )
        .ok()?;
    // `Option<Option<String>>`: `Some(None)` = riadok existuje a je živý,
    // `Some(Some(d))` = v koši od dňa `d`, `None` = riadok tu nestojí
    // (cross-book partner, alebo noha bez projekcie) — to je `?`, nie
    // chyba: „partner v tejto knihe nie je“ je platná odpoveď celému
    // pravidlu.
    let trashed: Option<Option<String>> = conn
        .query_row(
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            params![book_id, &other],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok();
    Some((other, trashed?))
}

/// **WI 470:** partnerova noha **cross-book** prevodu — druhý väzbový
/// riadok tej istej `link_id` stojí pod **inou** `book_id` (cross-book
/// `txn_transfer` píše každý riadok pod knihu svojej nohy, WI 443).
/// [`same_book_transfer_partner`] cross-book zámmerne netrefí — jej
/// `JOIN` hľadá partnera pod tou istou knihou; táto funkcia je jej
/// zrkadlo a dokopy držia pravidlo „kôš je kôš páru“ pre obe podoby páru
/// (D-37: jedno pravidlo, dve vetvy podľa toho, kde partner stojí).
///
/// Vracia `(book_id partnera, tx_id partnera, jeho `trashed_on`)` —
/// `None`, ak noha väzbu nemá, má pár v tej istej knihe (to rieši
/// [`same_book_transfer_partner`]), alebo je osamotený riadok z archívu
/// (WI 443 `wi443_archiv_…`: partner v tejto DB nestojí, single-leg
/// operácia je jediné, čo dáva zmysel).
fn cross_book_transfer_partner(
    store: &Store,
    book_id: &str,
    tx_id: &str,
) -> Option<(String, String, Option<String>)> {
    let conn = store.read_conn();
    let (other_book, other_tx): (String, String) = conn
        .query_row(
            "SELECT o.book_id, o.tx_id FROM fin_transfer_link l \
             JOIN fin_transfer_link o \
               ON o.link_id = l.link_id \
              AND NOT (o.book_id = l.book_id AND o.tx_id = l.tx_id) \
             WHERE l.book_id = ?1 AND l.tx_id = ?2 AND o.book_id <> ?1 \
             LIMIT 1",
            params![book_id, tx_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    // Rovnaká trojhodnotová logika ako `same_book_transfer_partner`:
    // `Some(None)` = partner žije, `Some(Some(d))` = partner je v koši,
    // `None` = partnerova noha tu nestojí (cudzia DB po obnove z archívu)
    // — to je platná odpoveď, nie chyba.
    let trashed: Option<Option<String>> = conn
        .query_row(
            "SELECT trashed_on FROM fin_transaction WHERE book_id = ?1 AND tx_id = ?2",
            params![&other_book, &other_tx],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok();
    Some((other_book, other_tx, trashed?))
}

/// `DELETE /m/finance/books/{b}/transactions/{t}` — mäkké zmazanie.
/// Bez `?on=` nastaví uzol `trashed_on` na dátum transakcie (deň koša je
/// vylúčený, takže položka zmizne od svojho dňa). `?on=` mení deň koša;
/// späť sa dá cez `POST …/restore`.
///
/// **WI 441 (rez 2):** cieľová noha prevodu tej istej knihy dostane
/// vlastný `txn_delete` naraz — kôš je kôš páru, nie nohy (pozri
/// [`same_book_transfer_partner`]).
///
/// **WI 441 (rez 3, podmienka 2):** kôš oboch nôh je **jedna transakcia**
/// ([`submit_pair_delete`]) — ak brána partnerovej nohy zlyhá (D-43 zámok
/// jej účta, súbežná zmena), nezmazá sa **ani** cielená noha a REST vráti
/// chybu. Napoly zmazaný pár tu nie je možný.
///
/// **WI 470 (rozhodnutie riaditeľa, voľba A):** to isté platí pre
/// **cross-book** pár — partnerova noha stojí v druhej knihe a kôš je
/// stále **jedna** operácia: dva `txn_delete`, jeden v kanáli `fin:A`,
/// druhý v kanáli `fin:B`, v jednej transakcii (pozri
/// [`cross_book_transfer_partner`]). Brána partnerovej nohy kontroluje
/// rolu volajúceho **v oboch knihách** ([`submit_pair_delete`]); bez práva
/// v druhej knihe padá celá operácia existujúcim kódom (`not_member`) a
/// nezapisuje sa nič. Pôvodné „partner cross-book sa mazať nedotýka“
/// (WI 90) zanechával v druhej knihe živú nohu bez väzby → fantómny
/// príjem/výdaj (merané na karte).
pub async fn delete_txn(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "txn_delete")?;
    let partner = same_book_transfer_partner(&store, &book_id, &tx_id);
    // **WI 470:** cross-book partner — druhý riadok väzby pod inou knihou.
    // Hľadá sa len ak ten same-book nie je (pár má práve dvoch členov).
    let cross = if partner.is_none() {
        cross_book_transfer_partner(&store, &book_id, &tx_id)
    } else {
        None
    };
    drop(store);
    let mut data = Map::new();
    data.insert("tx_id".into(), json!(tx_id));
    if let Some(v) = q.expected_on() {
        data.insert("trashed_on".into(), json!(v));
    }
    // partnerova noha: kôš páru, nie kôš nohy. Len ak **žije** — partner
    // v koši už mazať netreba (a brán by `txn_not_found`). **Rez 3:**
    // obe `txn_delete` idú do jednej transakcie, nie za seba; **WI 470:**
    // kanál partnerovej nohy je kanál jej knihy.
    let pair = match (&partner, &cross) {
        (Some((ptx, None)), _) => Some((book_id.clone(), ptx.clone())),
        (None, Some((pbook, ptx, None))) => Some((pbook.clone(), ptx.clone())),
        _ => None,
    };
    let ack = if let Some((pbook, ptx)) = pair {
        let mut pdata = Map::new();
        pdata.insert("tx_id".into(), json!(ptx));
        if let Some(v) = q.expected_on() {
            pdata.insert("trashed_on".into(), json!(v));
        }
        submit_pair_delete(
            &st,
            &book_id,
            &pbook,
            &who,
            Value::Object(data),
            Value::Object(pdata),
        )?
    } else {
        submit(&st, &book_id, &who, "txn_delete", Value::Object(data), None)?
    };
    Ok(Json(ack))
}

/// `POST /m/finance/books/{b}/transactions/{t}/restore`
///
/// **WI 441 (rez 2):** návrat z koša je inverzný ku košu — partnerova
/// noha tej istej knihy sa vracia naraz (pozri
/// [`same_book_transfer_partner`]).
///
/// **WI 441 (rez 3, podmienka 2):** aj obnova páru je **jedna transakcia**
/// ([`submit_pair_delete`]) — polovičná obnova (jedna noha živá, partner v
/// koši) by bola ten istý fantóm ako polovičný kôš, preto ani tu nesmie
/// vzniknúť: zlyhanie partnerovej brány roluje obnovu cielené nohy.
///
/// **WI 470:** inverzia platí aj pre **cross-book** pár — obnova jednej
/// nohy vráti **obe** nohy aj oba väzbové riadky, dva `txn_delete`
/// (`trashed_on: null`) v dvoch kanáloch, jedna transakcia. Bez práva v
/// druhej knihe padá celá obnova existujúcim kódom brány a nič sa
/// nemení (rovnaká veta ako pri koši).
pub async fn restore_txn(
    State(st): State<ModuleRouterState>,
    headers: HeaderMap,
    Path((book_id, tx_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&st.store);
    let who = caller(&store, &headers)?;
    require_action(&store, &book_id, &who, "txn_delete")?;
    let partner = same_book_transfer_partner(&store, &book_id, &tx_id);
    // **WI 470:** cross-book partner (pozri [`cross_book_transfer_partner`]).
    let cross = if partner.is_none() {
        cross_book_transfer_partner(&store, &book_id, &tx_id)
    } else {
        None
    };
    drop(store);
    let mut data = Map::new();
    data.insert("tx_id".into(), json!(tx_id));
    // explicitne `null`: `apply_txn_delete` rozlišuje „pole chýba" (kôš) od
    // „pole s null" (obnova). Bez tohto riadku by obnova znamenala ďalšie
    // zmazanie — komentár bez hodnoty je len dekorácia.
    data.insert("trashed_on".into(), Value::Null);
    // partner v koši: obnova páru, nie obnovy nohy — tej istej knihy
    // (WI 441) aj druhej knihy (WI 470). Len ak bol v koši — živého
    // partnera netreba (a brán by `not_trashed`). **Rez 3:** obe operácie
    // idú do jednej transakcie, nie za seba.
    let pair = match (&partner, &cross) {
        (Some((ptx, Some(_))), _) => Some((book_id.clone(), ptx.clone())),
        (None, Some((pbook, ptx, Some(_)))) => Some((pbook.clone(), ptx.clone())),
        _ => None,
    };
    let ack = if let Some((pbook, ptx)) = pair {
        let mut pdata = Map::new();
        pdata.insert("tx_id".into(), json!(ptx));
        pdata.insert("trashed_on".into(), Value::Null);
        submit_pair_delete(
            &st,
            &book_id,
            &pbook,
            &who,
            Value::Object(data),
            Value::Object(pdata),
        )?
    } else {
        submit(&st, &book_id, &who, "txn_delete", Value::Object(data), None)?
    };
    Ok(Json(ack))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **WI 444 — komentár nesmie číslovať `REJECT_CODES`.**
    ///
    /// Tri komentáre tvrdili „52 hlavičiek"; zmeraných bolo **152** (152
    /// unikátnych, 0 duplikátov). Počet rastúceho zoznamu je odvodená
    /// hodnota, ktorú nik neudržiava — prameňom je konštanta sama (D-37).
    ///
    /// Pravidlo stráže: komentárový riadok, ktorý menuje `REJECT_CODES`,
    /// nesmie v tej istej vete tvrdiť počet („… hlavičiek"). Práve toto
    /// znenie nie je výnimka — táto veta číslo netvrdí. (Prvá verzia stráže
    /// zakazovala akúkoľvek cifru v riadku a spadla sama na sebe: „WI 444".)
    /// Test číta zdroj, nie kópiu — rovnaký prístup ako
    /// `straz_hlavicky_mapovania_sedia_na_vety_brany`.
    #[test]
    fn straz_komentar_ncisluje_reject_codes() {
        for sub in [
            "src/modules/finance/rest_accounts.rs",
            "src/modules/finance/error_envelope.rs",
        ] {
            let soubor = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(sub);
            let text = std::fs::read_to_string(&soubor)
                .unwrap_or_else(|e| panic!("stráž nevie čítať {}: {e}", soubor.display()));
            for riadok in text.lines() {
                let t = riadok.trim_start();
                if !t.starts_with("//") || !t.contains("REJECT_CODES") {
                    continue;
                }
                assert!(
                    !t.contains("hlavičiek"),
                    "{sub}: komentár tvrdí počet hlavičiek `REJECT_CODES` — \
                     počet nie je nič, čo by niekto udržiaval: {t}"
                );
            }
        }
    }

    /// **WI 149 — meranie poradia v `REJECT_CODES`.**
    ///
    /// `reject()` prechádza tabuľku po poradí a prvý `msg.contains(head)`
    /// vyhráva. Správa o neznamom kľúči obsahuje zoznam povolených kľúčov,
    /// v ktorom je pri `txn_update` aj slovo `expected_version` — keby
    /// položka `unknown_field` stála až za ním, doménové odmietnutie by
    /// dostalo **409 `expected_version`** (konflikt s verziou), čo je
    /// klamanie.
    ///
    /// Prečo unit test a nie HTTP: pre `txn_create`/`txn_update` odpovie
    /// neznámy kľúč skôr DTO (`CodedJson`), takže táto vetva `reject()` po
    /// HTTP dnes nedosiahne. Tvrdiť o nej niečo bez merania by bolo porušenie
    /// D-74, preto sa meria priamo na funkcii, ktorá to rozhoduje.
    #[tokio::test]
    async fn reject_mapuje_unknown_field_pred_expected_version() {
        // **D-127:** testuje surovú hlavičku brány — `sql_err` (=
        // `StoreError::ModuleFailure`) pridá `modul: ` až v Display a
        // `reject()` ho oreže; simuloval sme to ručne, to je dvojitá
        // predpona a meranie v tom nemá čo hľadať.
        let msg = "unknown_field: kľúč „expected_verzion“ v tejto operácii \
                   nepatrí (dovolené: tx_id, date, amount, category_id, payee_id, \
                   note, status, splits, expected_version)";
        let resp = reject(&sql_err(msg)).into_response();
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "neznámy kľúč nie je konflikt so stavom knihy"
        );
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v["code"].as_str(),
            Some("unknown_field"),
            "poradie v tabuľke rozhoduje — inak by vyhral `expected_version`: {v}"
        );
    }

    /// Rozparsuje odpoveď `reject()` na `(status, JSON)`. Meranie ide priamo po
    /// funkcii, ktorá kód rozhoduje — HTTP cesta k odmietnutiu ani k jednému
    /// mapovaniu v tejto tabuľke nedosiahne (pozri dôvod vyššie).
    async fn odpoved_reject(msg: &str) -> (StatusCode, Value) {
        let resp = reject(&sql_err(msg)).into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// **WI 162 — meranie: `account_immutable` má vlastný strojový kód.**
    ///
    /// Brána (`accounts::validate_shape`, `txn_update` s `account_id`) odpovie
    /// `account_immutable: transakcia sa neda presunut medzi uctami (iný rez)`;
    /// `StoreError::ModuleFailure` z neho je reťazec s predponou `modul: `.
    /// Pred WI 162 tabuľka túto hlavičku neobsahla, `reject()` padol na fallback
    /// a klient dostal **422 `rejected`** — vecne správne, strojovo nerozlíšiteľné
    /// (D-68/D-75). Zmerané: status bol 422 aj pred zmenou, mení sa len kód.
    ///
    /// Test meria **obe** strany poradia, ktoré je v tomto súbore záťažové:
    /// - správa o `account_immutable` neobsahuje žiadnu inú hlavičku tabuľky
    ///   (konkrétne nie `account_not_found`), takže jej kód nerozhoduje
    ///   umiestnenie položky — prvý `contains` ju nájde až na novom mieste;
    /// - skutočnému `account_not_found` nesmie nová položka ukradnúť jeho kód.
    #[tokio::test]
    async fn reject_mapuje_account_immutable_a_nie_rejected() {
        let (status, v) =
            odpoved_reject("account_immutable: transakcia sa neda presunut medzi uctami (iný rez)")
                .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "status sa WI 162 nesmie zmeniť — pred zmenou o ňom rozhodoval fallback"
        );
        assert_eq!(
            v["code"].as_str(),
            Some("account_immutable"),
            "kód musí menovať dôvod, nie všeobecné `rejected`: {v}"
        );

        // Druhá strana merania: nová položka nesmie ukradnúť susedné mapovanie.
        let (status, v) = odpoved_reject("account_not_found: účet neexistuje").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "404 ostáva 404: {v}");
        assert_eq!(
            v["code"].as_str(),
            Some("account_not_found"),
            "`account_immutable` nie je podslovom tejto správy: {v}"
        );
    }

    /// **WI 162 rez 2 — meranie poradia dvoch položiek v `REJECT_CODES`.**
    ///
    /// Rozhodnutie riaditeľa #1730: `expected_version` zadaný v obálke `fin.op`
    /// **aj** v `data` s rôznymi hodnotami je 422 `expected_version_conflict`,
    /// nie 409. Hlavička novej položky obsahuje `expected_version` ako podslovu
    /// a `reject()` berie **prvý** `msg.contains(head)` — položka preto musí
    /// stáť pred `("expected_version", CONFLICT, …)`.
    ///
    /// Meria sa **obe** strany, lebo poradie rozhoduje obojsmerne:
    /// 1. konflikt musí vyhrať `expected_version_conflict` — inak by klient
    ///    dostal 409 `expected_version` a uzol by ticho zvolil jednu stranu,
    ///    čo je presne to, čo rozhodnutie zakazuje;
    /// 2. bežná nezhoda verzie musí stále dostať 409 `expected_version` — novej
    ///    položke nesmie ukradnúť kód (jej hlavička nie je podslovou správy
    ///    o nezhode, to overuje práve toto meranie).
    ///
    /// Prečo opäť unit test a nie HTTP: REST DTO `TxnUpdate` má jediné
    /// `expected_version` a vkladá ho do obálky (`submit`), takže konflikt
    /// dvoch hodnôt cez REST vôbec nevzniká — vzniká len na WS ceste, kde
    /// HTTP status nie je. Kód a status pre HTTP o nich rozhoduje táto
    /// tabuľka, preto sa meria priamo na nej (D-74: netvrdiť o kóde, ktorý
    /// nik nemeral).
    #[tokio::test]
    async fn reject_mapuje_expected_version_conflict_pred_expected_version() {
        // 1) konflikt: nová položka MUSÍ vyhrať pred staršou
        //    (D-127: surová hlavička brány, predponu `modul: ` pridáva
        //     Display a `reject()` ju oreže — v teste nemá čo robiť)
        let (status, v) = odpoved_reject(
            "expected_version_conflict: obalka tvrdi verziu 3, data tvrdia \
             verziu 5 — operacia nesmie ticho zvolit jednu stranu",
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "rozporný dopyt nie je konflikt so stavom riadka — je to dopyt, \
             ktorému nerozumieme: {v}"
        );
        assert_eq!(
            v["code"].as_str(),
            Some("expected_version_conflict"),
            "poradie v tabuľke rozhoduje — keby `expected_version` stáť skôr, \
             klient by dostal 409 a uzol by ticho uprednostnil jednu stranu: {v}"
        );

        // 2) bežná nezhoda verzie: stará položka MUSÍ ostať 409 `expected_version`
        let (status, v) =
            odpoved_reject("modul: expected_version: riadok je na verzii 2, operacia cakala 1")
                .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "nezhoda verzie so stavom riadka zostáva 409: {v}"
        );
        assert_eq!(
            v["code"].as_str(),
            Some("expected_version"),
            "`expected_version_conflict` nie je podslovou tejto správy, nesmie \
             ju premenovať: {v}"
        );
    }

    /// **WI 275 (D-159) — meranie poradia `currency_scale_unknown` vs
    /// `currency_scale` v `REJECT_CODES` (D-126).**
    ///
    /// Hlavička novej položky obsahuje `currency_scale` ako podslovu a
    /// `reject()` berie **prvý** `msg.contains(head)` — položka preto musí
    /// stáť pred `("currency_scale", …)`. Meria sa **obe** strany, lebo
    /// poradie rozhoduje obojsmerne:
    /// 1. odmietnutie „chýba deklarácia mierky“ MUSÍ dostať 400
    ///    `currency_scale_unknown` — keby vyhral starší head, klient by
    ///    nedokázal rozlíšiť „mierka nesedí“ od „mierka sa nesmie domýšľať“
    ///    (D-68: FE vetví podľa kódu);
    /// 2. bežné mierkové odmietnutie (`amount_to_minor`/`check_amount_scale`)
    ///    MUSÍ ostať 400 `currency_scale` — nový head mu nesmie ukradnúť kód.
    ///
    /// Prečo unit test: rovnako ako pri `expected_version_conflict` (WI 162
    /// rez 2) a `unknown_field` (WI 149) rozhoduje o kóde táto tabuľka;
    /// meriame priamo na funkcii, ktorá to rozhoduje (D-74).
    #[tokio::test]
    async fn reject_mapuje_currency_scale_unknown_pred_currency_scale() {
        // 1) chýbajúca deklarácia: nová položka MUSÍ vyhrať pred staršou
        let (status, v) = odpoved_reject(
            "currency_scale_unknown: vlastna mena musi niesť deklarovany \
             currency_scale (0..=8); D-75 zakazuje domyslat skalu neznamemu kodu",
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "zlý dopyt (chýba deklarácia) nie je konflikt so stavom knihy: {v}"
        );
        assert_eq!(
            v["code"].as_str(),
            Some("currency_scale_unknown"),
            "poradie v tabuľke rozhoduje — keby `currency_scale` stál skôr, \
             klient by dostal cudzí kód a nevedel, že má pridať `currency_scale`: {v}"
        );

        // 2) bežné mierkové odmietnutie: stará položka MUSÍ ostať 400 `currency_scale`
        let (status, v) = odpoved_reject(
            "currency_scale: amount '12.345' ma 3 desatinných miest, skala meny je 2",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "mierka zostáva 400: {v}");
        assert_eq!(
            v["code"].as_str(),
            Some("currency_scale"),
            "`currency_scale_unknown` nie je podslovou tejto správy, nesmie \
             ju premenovať: {v}"
        );
    }

    /// **D-127 (#2235) — meranie na mapovaní, nie v handleroch.**
    ///
    /// `StoreError::ModuleFailure` prida k hláške brány predponu `modul: `
    /// (`store.rs:713`). Tá je interný detail mapovania — klient ju nesmie
    /// vidieť, lebo fixtúra `contracts/finance/error_*.json` je byte-exact
    /// kópiou obálky. `reject()` ju oreže; test meria obe strany:
    /// - správa s predponou (skutočný výstup Display) príde ku klientovi
    ///   **bez** nej a inak po znaku rovnaká,
    /// - správa bez predpony (ručné volanie, nie cez Display) ostane
    ///   nedotknutá — orezávanie nie je premazávanie.
    #[tokio::test]
    async fn reject_oreze_predponu_modul_d127() {
        // skutočná cesta: `sql_err(reason)` → Display pridá `modul: ` →
        // `reject()` oreže → klient vidí presne hlavičku brány
        let (status, v) = odpoved_reject(
            "category_trashed: kategoria 11111111-1111-4111-8111-111111111111 \
             je v kosu (od 2026-04-02) — nove priradenie transakcie je zakazane",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        let error = v["error"].as_str().unwrap_or_default();
        assert!(
            !error.starts_with("modul: "),
            "klientská správa nesmie niesť internú predponu (D-127): {error}"
        );
        assert!(
            error.starts_with("category_trashed:"),
            "orezanie nesmie ušknúť nič z hlavičky brány: {error}"
        );
    }

    /// **WI 328 — `reject()` nesmie pustiť surovú vetu SQLite ku klientovi.**
    ///
    /// Dosiaľ to nedokazoval žiadny test: `reject()` volá helper s prázdym
    /// kódom, takže schémová poistka v `client_detail` na tejto ceste
    /// neplatila a `REJECT_CODES` neobsahuje ani jednu
    /// UNIQUE/FK hlavičku — veta by padla do generického 422 `rejected`
    /// presne s textom uzla. Test ide skutočnou cestou:
    /// `sql_err` → `StoreError::ModuleFailure` → `Display` pridá `modul: ` →
    /// `reject()` → HTTP obálka.
    ///
    /// Beží v tvrdej bráne `test` (`.gitlab-ci.yml:289`,
    /// `cargo test --workspace --locked`), nie v `contracts` — nič tu
    /// nepíše fixtúru, mení sa správanie mapovania.
    #[tokio::test]
    async fn reject_nepusti_surovu_schemu_k_clientovi() {
        // (1) surová veta S hlavičkou: hlavička musí ostať (mapovanie N5),
        //     telo musí byť fallback
        let (status, v) = odpoved_reject(
            "category_create: UNIQUE constraint failed: fin_category.book_id, fin_category.name",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        let error = v["error"].as_str().unwrap_or_default();
        assert!(
            error.starts_with("category_create: "),
            "hlavička kódu je mechanizmus mapovania, musela ostať: {error}"
        );
        assert!(
            error.contains(error_envelope::SCHEMA_FALLBACK),
            "klient nesmie vidieť telo SQLite vety: {error}"
        );
        assert!(
            !error.contains("fin_category") && !error.contains("UNIQUE constraint"),
            "unikla schéma (D-127): {error}"
        );

        // (2) surová veta BEZ hlavičky: žiadna umelá hlavička, len fallback
        let (status, v) = odpoved_reject("FOREIGN KEY constraint failed").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert_eq!(
            v["error"].as_str().unwrap_or_default(),
            error_envelope::SCHEMA_FALLBACK,
            "veta bez hlavičky kódu musí dostať presne fallback"
        );

        // (3) kontrola, že guard nie je prepisovač: naša veta ostáva slovo od slova
        //     a mapovanie `REJECT_CODES` si ponechá svoj vlastný status aj kód
        //     (zmerané: táto hlavička je mapovaná na 400 `invoice_amount`,
        //     nie na 422 `rejected` — guard do toho nesiaha).
        let (status, v) = odpoved_reject("invoice_amount: amount_minor musi byt cele cislo").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(
            v["code"].as_str().unwrap_or_default(),
            "invoice_amount",
            "mapovanie kódu sa nesmie zmeniť: {v}"
        );
        assert_eq!(
            v["error"].as_str().unwrap_or_default(),
            "invoice_amount: amount_minor musi byt cele cislo",
            "guard nesmie prepisovať text, ktorý schémou nie je (D-69)"
        );
    }

    /// **WI 206 — stráž: `REJECT_CODES` nesmie obsahovať dva záznamy s rovnakým head.**
    ///
    /// `reject()` prechádza tabuľku po poradí a berie **prvý**
    /// `msg.contains(head)` (D-126), takže duplicitný head nie je kozmetika:
    /// druhý záznam by bol nedosiahnuteľný a jeho status by klamal. Stráž je
    /// deterministická (žiadny I/O, žiadny clock, číta priamo tabuľku) a
    /// spúšťa sa v oboch zostavách CI (`test` aj `test-light`).
    #[test]
    fn straz_reject_codes_neobsahuje_dvojity_head() {
        let mut uz_videne = std::collections::HashSet::new();
        for (head, _mapovanie) in REJECT_CODES {
            assert!(
                uz_videne.insert(*head),
                "`REJECT_CODES` obsahuje head `{head}` dvakrát — druhý záznam \
                 je nedosiahnuteľný (prvý `contains` vyhráva, D-126) a jeho \
                 status klame"
            );
        }
    }

    /// **WI 330 — `rozloz_unknown_field` drží oba zmerané tvary serde textu.**
    ///
    /// Oba reťazce nie sú vynájdené: prvý je presne hodnota, ktorú produkovala
    /// fixtúra `contracts/finance/error_unknown_field_reconcile.json` (tvar
    /// `expected \`a\` or \`b\``), druhý je zmerané odmietnutie z dokumentácie
    /// testu `wi162_prevod_neznamy_kluc_422_s_kodom_unknown_field` (tvar
    /// `expected one of \`a\`, \`b\`, …`). Dva tvary sa delia inak, preto sa
    /// testujú obe — jeden parser na jednej ukážke by bol falošná istota.
    ///
    /// Test nie je vymenovaný v `script:` jobu `contracts`; beží v tvrdej
    /// bráne `test` (`.gitlab-ci.yml:289`, `cargo test --workspace --locked`).
    #[test]
    fn rozloz_unknown_field_drzi_obazmerany_tvar_serde_textu() {
        let tvar_or = "Failed to deserialize the JSON body into the target type: \
                       txid: unknown field `txid`, expected `tx_ids` or `status` \
                       at line 1 column 79";
        let (kluc, povolene) = rozloz_unknown_field(tvar_or).expect("tvar `or` sa musí rozložiť");
        assert_eq!(kluc, "txid");
        assert_eq!(povolene, vec!["tx_ids", "status"]);

        let tvar_one_of = "Failed to deserialize the JSON body into the target type: \
                           amounte: unknown field `amounte`, expected one of `account_id`, \
                           `to_book_id`, `to_account_id`, `date`, `amount`, `note`, `status` \
                           at line 1 column 79";
        let (kluc2, povolene2) =
            rozloz_unknown_field(tvar_one_of).expect("tvar `one of` sa musí rozložiť");
        assert_eq!(kluc2, "amounte");
        assert_eq!(povolene2.len(), 7, "celý zoznam: {povolene2:?}");
        assert_eq!(povolene2[0], "account_id");
        assert_eq!(povolene2[6], "status");
    }

    /// **WI 330 — výsledná klientská veta neobsahuje súradnicu ani cudzí text.**
    ///
    /// Kontroluje celú cestu, nie len parser: veta sa stavia v
    /// `accounts::unknown_field_veta`, takže test zároveň drží D-37 (tá istá
    /// funkcia ako na modulovej ceste) a zákaz súradnice z karty.
    #[test]
    fn klientska_veta_neobsahuje_suradnicu_ni_surovy_text() {
        let text = "Failed to deserialize the JSON body into the target type: \
                    txid: unknown field `txid`, expected `tx_ids` or `status` \
                    at line 1 column 79";
        let (kluc, povolene) = rozloz_unknown_field(text).expect("rozložené");
        let veta = accounts::unknown_field_veta(kluc, &povolene);
        assert_eq!(
            veta,
            "unknown_field: kľúč „txid“ v tejto operácii nepatrí (dovolené: tx_ids, status)"
        );
        for nepripustny in ["at line ", "Failed to deserialize", "unknown field"] {
            assert!(
                !veta.contains(nepripustny),
                "klientská veta obsahuje {nepripustny:?}: {veta}"
            );
        }
    }

    /// **WI 330 — textu, ktorému nerozumieme, nesmieme veriť polovične.**
    ///
    /// `None` je povinná odpoveď: volajúci vtedy pošle všeobecnú vetu a surový
    /// text hodí do logu. Polovične rozložený reťazec by bol horší než
    /// mlčanie — klient by dostal zmes angličtiny a slovenčiny.
    #[test]
    fn rozloz_unknown_field_odmietne_text_ktoremu_nerozumieme() {
        assert!(rozloz_unknown_field("unknown field txid, expected tx_ids").is_none());
        assert!(rozloz_unknown_field("unknown field `txid`,").is_none());
        assert!(rozloz_unknown_field("syntaktická chyba JSON at line 1 column 2").is_none());
    }
}
