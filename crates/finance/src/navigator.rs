//! Navigátor ako **doménový model** (MYHSN-78 / F18c) — nie UI.
//!
//! F18c rieši to, čo UI len zobrazí: zoskupenie podľa typu, zbalenie,
//! filter len obľúbené, skrytie zatvorených, vlastné poradie, **vlastné
//! názvy sekcií** ([`NavigatorSettings::section_labels`], doc 1018 §2.3)
//! a **súčty skupín v základnej mene knihy**.
//!
//! # Determinizmus
//! Žiadna hash-mapa neovplyvňuje poradie. Skupiny sa zbierajú do
//! `BTreeMap` (zoradené podľa `GroupKey::Ord`) a následne sa preložia
//! podľa explicitného `group_order`; účty vnútri skupiny sa radia podľa
//! explicitného `account_order` a zvyšok podľa `(názov, id)`. Dva prechody
//! tou istou knihou dajú identické poradie aj identické sumy.
//!
//! # Dve sumy, ktoré sa nezhodujú — a majú sa líšiť
//! Položky skupiny sa prevádzajú cez [`crate::convert`], ktorý zaokrúhli
//! **raz pri zápise** (D-35). Súčet skupiny sa počíta inak: sčíta sa
//! **neprevedený presný súčin** všetkých zostatkov a zaokrúhli sa **raz na
//! konci**. Preto
//!
//! ```text
//! Σ round(xᵢ)  ≠  round(Σ xᵢ)
//! ```
//!
//! Obe čísla sú v modeli zámerne: [`NavigatorGroup::total_base`] je oficiálny
//! súčet skupiny (jedno zaokrúhlenie na konci) a
//! [`NavigatorGroup::sum_of_rounded_conversions`] je súčet toho, čo UI
//! ukáže na riadkoch. Rovnaké poznanie ako pri F18b: zaokrúhlenie sa
//! nesmie robiť dvakrát ani sa musí zhodovať so súčtom riadkov.

use core::fmt;

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::account::{name_key, Account, AccountStatus};
use crate::account_type::{GroupKey, MAX_SECTION_NAME_CHARS};
use crate::balance::{balance_as_of, Posting};
use crate::book::AccountBook;
use crate::currency::Currency;
use crate::error::{AccountError, NavigatorError};
use crate::ids::AccountId;
use crate::money::Money;
use crate::rate::{convert, Date, RateRecord};

/// Politika pri chýbajúcom kurze.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatePolicy {
    /// Bez kurzu je projekcia chyba — nič sa nezobrazí ticho.
    Strict,
    /// Účet sa vynechá a zapíše sa do [`NavigatorGroup::excluded`].
    Skip,
}

/// Nastavenie navigátora. Poradie je **vlastné**, nie odvodené od hash-mapy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NavigatorSettings {
    /// Zobraziť len obľúbené účty.
    pub favorites_only: bool,
    /// Skryť zatvorené účty.
    pub hide_closed: bool,
    /// Kľúče skupín ([`GroupKey::to_text`]), ktoré sú zbalené.
    pub collapsed: Vec<String>,
    /// Vlastné poradie skupín; nemennované skupiny nasledujú za nimi
    /// v deterministickom poradí `GroupKey::Ord`.
    pub group_order: Vec<String>,
    /// Vlastné poradie účtov (naprieč skupinami); nemennované účty
    /// nasledujú za nimi zoradené podľa `(názov, id)`.
    pub account_order: Vec<AccountId>,
    /// **Vlastné názvy sekcií** (doc 1018 §2.3, položka M). Kľúč je
    /// [`GroupKey::to_text`] — rovnaká kanonizácia ako pri `group_order` —
    /// a hodnota je prepísaný zobrazovací názov sekcie. Sekcia bez záznamu
    /// používa výchozí názov ([`crate::AccountType::group_title`]).
    /// `BTreeMap`, nie hash-mapa: iterácia aj porovnanie sú deterministické.
    /// **Poradie skupín sa týmto poľom nemení** — labels prepisujú len titul.
    /// Validuje write-path ([`crate::AccountOpKind::SetNavigator`] →
    /// [`NavigatorSettings::normalized`]); projekcia nastavenie tiež
    /// preverí ([`NavigatorError::InvalidSettings`]), aby sa chybný label
    /// nedostal do zobrazenia ani mimo knihy.
    pub section_labels: BTreeMap<String, String>,
}

impl NavigatorSettings {
    /// Overí vlastné názvy sekcií a vráti kópiu s **orezanými** labelmi.
    /// Volá ju write-path pred uložením — nastavenie s chybným labelom sa
    /// do knihy ani do logu operácií nedostane.
    ///
    /// - kľúč musí ísť prečítať ([`GroupKey::from_text`]), inak
    ///   [`AccountError::UnknownGroupKey`] — záznam mimo `builtin:`/`section:`
    ///   by nemohol patriť žiadnej sekcii;
    /// - label po orezaní nesmie byť prázdny ([`AccountError::SectionLabelEmpty`])
    ///   — tichý fallback na výchozí názov by zmizol rozdiel medzi „bez
    ///   vlastného názvu“ a „sekcia pomenovaná prázdnym reťazcom“;
    /// - riadiace znaky → [`AccountError::FieldControlChars`], dĺžka cez
    ///   [`MAX_SECTION_NAME_CHARS`] → [`AccountError::FieldTooLong`]
    ///   (zhodné limity ako pri názve sekcie vlastného typu).
    ///
    /// Label pre skupinu, ktorá v knihe zatiaľ nie je, je **v poriadku** —
    /// používateľ môže sekciu pomenovať skôr, než do nej presunie účet.
    pub fn normalized(&self) -> Result<NavigatorSettings, AccountError> {
        let mut next = self.clone();
        for (key, label) in &mut next.section_labels {
            if GroupKey::from_text(key).is_none() {
                return Err(AccountError::UnknownGroupKey { text: key.clone() });
            }
            *label = label.trim().to_string();
            if label.is_empty() {
                return Err(AccountError::SectionLabelEmpty { group: key.clone() });
            }
            if label.chars().any(char::is_control) {
                return Err(AccountError::FieldControlChars {
                    field: "section_label",
                });
            }
            if label.chars().count() > MAX_SECTION_NAME_CHARS {
                return Err(AccountError::FieldTooLong {
                    field: "section_label",
                    got: label.chars().count(),
                    max: MAX_SECTION_NAME_CHARS,
                });
            }
        }
        Ok(next)
    }
}

/// Čítací pohľad na transakcie jedného účtu. Priechod medzi F18c a F18d:
/// F18d dodá položky, F18c ich len číta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPostings<'a> {
    pub account: AccountId,
    pub postings: &'a [Posting],
}

/// Dotaz pre navigátor. Dátum nesie volajúci — doména nepoužíva `now()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigatorQuery {
    pub as_of: Date,
    pub include_future: bool,
    pub rate_policy: RatePolicy,
    pub settings: NavigatorSettings,
}

impl NavigatorQuery {
    pub fn new(as_of: Date) -> Self {
        NavigatorQuery {
            as_of,
            include_future: false,
            rate_policy: RatePolicy::Strict,
            settings: NavigatorSettings::default(),
        }
    }
}

/// Riadok navigátora.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigatorItem {
    pub account_id: AccountId,
    pub name: String,
    pub account_type_key: String,
    pub status: AccountStatus,
    pub favorite: bool,
    pub icon: Option<String>,
    /// Zostatok v mene účtu.
    pub balance: Money,
    /// Zostatok v základnej mene knihy, zaokrúhlený **raz** (`convert`).
    /// `None` len pri [`RatePolicy::Skip`] s chýbajúcim kurzom.
    pub balance_base: Option<Money>,
}

/// Skupina účtov (vstavaný typ alebo sekcia vlastných typov).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigatorGroup {
    pub key: GroupKey,
    /// **Efektívny titul skupiny:** vlastný názov zo
    /// [`NavigatorSettings::section_labels`] (ak pre tento kľúč existuje),
    /// inak výchozí názov (label typu / názov sekcie vlastného typu).
    /// Flutter UI (F18a) zobrazuje presne toto pole.
    pub title: String,
    pub expanded: bool,
    pub items: Vec<NavigatorItem>,
    /// **Oficiálny súčet skupiny:** presný súčet neprevedených hodnôt,
    /// prevedený a zaokrúhlený **raz na konci**.
    pub total_base: Money,
    /// Súčet už zaokrúhlených prevodov z riadkov. Spravidla sa **nerovná**
    /// `total_base` — nie je to chyba, sú to dve rôzne otázky.
    pub sum_of_rounded_conversions: Money,
    /// Účty vynechané pre chýbajúci kurz (len pri [`RatePolicy::Skip`]).
    pub excluded: Vec<AccountId>,
}

/// Výsledok navigátora.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Navigator {
    pub base_currency: Currency,
    pub groups: Vec<NavigatorGroup>,
}

impl Navigator {
    /// Celkový súčet všetkých zobrazených skupín (sčíta už zaokrúhlené
    /// súčty skupín — presne to, čo UI sečte pod seba).
    pub fn grand_total(&self) -> Result<Money, NavigatorError> {
        let mut acc = Money::zero(self.base_currency.clone());
        for group in &self.groups {
            acc = acc
                .checked_add(&group.total_base)
                .map_err(|_| NavigatorError::DecimalOverflow)?;
        }
        Ok(acc)
    }
}

/// Postaví navigátor. Projekcia, nie dotaz na UI: vráti hotové čísla.
pub fn build_navigator(
    book: &AccountBook,
    postings: &[AccountPostings<'_>],
    rates: &[RateRecord],
    query: &NavigatorQuery,
) -> Result<Navigator, NavigatorError> {
    let base = book.base_currency.clone();
    // Nastavenie prejde normalizáciou aj v projekcii: pokiaľ prišlo cez
    // `SetNavigator`, je už orezané a platné (idempotentné). Ak ho volajúci
    // podal priamo mimo knihy, chybný label vráti chybu a nie tichý výstup.
    let settings = query
        .settings
        .normalized()
        .map_err(NavigatorError::InvalidSettings)?;
    let mut grouped: std::collections::BTreeMap<GroupKey, Vec<&Account>> = Default::default();
    for account in book.accounts() {
        if settings.favorites_only && !account.favorite {
            continue;
        }
        if settings.hide_closed && account.is_closed() {
            continue;
        }
        grouped
            .entry(account.account_type().group_key())
            .or_default()
            .push(account);
    }

    // Poradie skupín: explicitné, potom zvyšok v poradí BTreeMap.
    // Vlastné názvy sekcií do poradia **nevstupujú** — mení iba `group_order`
    // a `GroupKey::Ord`; test `custom_section_labels_do_not_change_group_order`
    // to meria priamo.
    let mut keys: Vec<GroupKey> = Vec::new();
    for text in &settings.group_order {
        if let Some(key) = GroupKey::from_text(text) {
            if grouped.contains_key(&key) && !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    for key in grouped.keys() {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }

    let mut groups = Vec::new();
    for key in keys {
        let accounts = grouped.remove(&key).unwrap_or_default();
        let accounts = order_accounts(accounts, &settings.account_order);
        let key_text = key.to_text();
        let default_title = accounts
            .first()
            .map(|a| a.account_type().group_title())
            .unwrap_or_else(|| key_text.clone());
        // Vlastný názov sekcie prepíše titul, nie identitu skupiny:
        // `key` zostáva kanonický a poradie sa počítalo pred týmto blokom.
        let title = settings
            .section_labels
            .get(&key_text)
            .cloned()
            .unwrap_or(default_title);
        let expanded = !settings.collapsed.contains(&key_text);

        let mut items = Vec::new();
        let mut excluded = Vec::new();
        // presná (nezaokrúhlená) suma v základnej mene pre skupinový súčet
        let mut exact_sum = Decimal::ZERO;
        let mut sum_of_rounded = Money::zero(base.clone());

        for account in accounts {
            let view = postings
                .iter()
                .find(|p| p.account == account.id)
                .map(|p| p.postings)
                .unwrap_or(&[]);
            let balance = balance_as_of(account, view, query.as_of).map_err(|e| match e {
                crate::AccountError::FieldCurrencyMismatch { .. } => {
                    NavigatorError::PostingCurrencyMismatch {
                        account: account.id,
                        expected: account.currency.code.clone(),
                        got: posting_currency_code(view, account),
                    }
                }
                crate::AccountError::Overflow => NavigatorError::DecimalOverflow,
                other => NavigatorError::Projection(other),
            })?;

            let (balance_base, exact) = if account.currency.is_same(&base) {
                (Some(balance.clone()), balance.to_decimal())
            } else {
                let pair = format!("{}/{}", account.currency.code, base.code);
                match rate_for(rates, &account.currency, &base, query.as_of)? {
                    None => {
                        if query.rate_policy == RatePolicy::Strict {
                            return Err(NavigatorError::MissingRate {
                                account: account.id,
                                pair,
                                as_of: query.as_of,
                            });
                        }
                        excluded.push(account.id);
                        (None, Decimal::ZERO)
                    }
                    Some(rate) => {
                        // presný súčin bez zaokrúhlenia pre skupinový súčet
                        let exact = balance
                            .to_decimal()
                            .checked_mul(rate)
                            .ok_or(NavigatorError::DecimalOverflow)?;
                        // riadok: jeden zaokrúhlený prevod (convert)
                        let rounded = convert(&balance, rate, &base).map_err(|_| {
                            NavigatorError::DecimalOverflow
                        })?;
                        (Some(rounded.clone()), exact)
                    }
                }
            };

            exact_sum = exact_sum
                .checked_add(exact)
                .ok_or(NavigatorError::DecimalOverflow)?;
            if let Some(converted) = &balance_base {
                sum_of_rounded = sum_of_rounded
                    .checked_add(converted)
                    .map_err(|_| NavigatorError::DecimalOverflow)?;
            }

            items.push(NavigatorItem {
                account_id: account.id,
                name: account.name.clone(),
                account_type_key: account.account_type().key(),
                status: account.status,
                favorite: account.favorite,
                icon: account.icon.clone(),
                balance,
                balance_base,
            });
        }

        // Jediné zaokrúhlenie skupinového súčtu — na konci.
        let total_base = Money::from_decimal_rounded(exact_sum, &base)
            .map_err(|_| NavigatorError::DecimalOverflow)?;

        groups.push(NavigatorGroup {
            key,
            title,
            expanded,
            items,
            total_base,
            sum_of_rounded_conversions: sum_of_rounded,
            excluded,
        });
    }

    Ok(Navigator {
        base_currency: base,
        groups,
    })
}

/// Explicitné poradie, potom zvyšok podľa `(názov, id)`. Stabile a
/// deterministicky — bez ohľadu na poradie vstupu.
fn order_accounts<'a>(
    mut accounts: Vec<&'a Account>,
    order: &[AccountId],
) -> Vec<&'a Account> {
    accounts.sort_by(|a, b| {
        let ia = order.iter().position(|id| *id == a.id);
        let ib = order.iter().position(|id| *id == b.id);
        match (ia, ib) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => core::cmp::Ordering::Less,
            (None, Some(_)) => core::cmp::Ordering::Greater,
            (None, None) => name_key(&a.name)
                .cmp(&name_key(&b.name))
                .then_with(|| a.id.cmp(&b.id)),
        }
    });
    accounts
}

/// Nájdi kurz `from → to` k dátumu `as_of`: najnovší záznam s
/// `date <= as_of`. Viac rôznych kurzov k tomu istému dátumu = chyba,
/// nie tichý výber.
pub fn rate_for(
    rates: &[RateRecord],
    from: &Currency,
    to: &Currency,
    as_of: Date,
) -> Result<Option<Decimal>, NavigatorError> {
    let mut best: Option<(Date, Decimal)> = None;
    for record in rates {
        if !record.pair.from.is_same(from) || !record.pair.to.is_same(to) {
            continue;
        }
        if record.date > as_of {
            continue;
        }
        match &best {
            None => best = Some((record.date, record.rate)),
            Some((date, rate)) => match record.date.cmp(date) {
                core::cmp::Ordering::Greater => best = Some((record.date, record.rate)),
                core::cmp::Ordering::Equal => {
                    if rate != &record.rate {
                        return Err(NavigatorError::AmbiguousRate {
                            pair: format!("{}/{}", from.code, to.code),
                            on: record.date,
                        });
                    }
                }
                core::cmp::Ordering::Less => {}
            },
        }
    }
    Ok(best.map(|(_, rate)| rate))
}

/// Mena prvej položky pohľadu — pre chybové hlásenie.
fn posting_currency_code(view: &[Posting], account: &Account) -> String {
    view.iter()
        .find(|p| !p.amount.currency.is_same(&account.currency))
        .map(|p| p.amount.currency.code.clone())
        .unwrap_or_else(|| account.currency.code.clone())
}

impl fmt::Display for Navigator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for group in &self.groups {
            writeln!(
                f,
                "{} [{}] {} {}",
                group.title,
                if group.expanded { "open" } else { "closed" },
                group.items.len(),
                group.total_base
            )?;
            for item in &group.items {
                let base = item
                    .balance_base
                    .as_ref()
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "—".to_string());
                writeln!(f, "  {} {} ({})", item.account_id, item.balance, base)?;
            }
        }
        match self.grand_total() {
            Ok(total) => write!(f, "spolu {total}"),
            Err(e) => write!(f, "spolu: chyba ({e})"),
        }
    }
}
