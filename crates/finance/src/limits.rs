//! Kreditný limit, čerpanie a výstraha pod minimálny zostatok (MYHSN-78 / F18c).
//!
//! Všetky hranice, ktoré zadanie vyžaduje, sú ošetrené **chybou alebo
//! explicitným variantom**, nikdy tichou nulou:
//! - **nulový limit** → [`Utilization::ZeroLimit`] (pomer by bol delenie
//!   nulou; vrátiť `0` by bolo klamanie),
//! - **záporný zostatok** → čerpanie je kladné (`−balance`),
//! - **limit v inej mene než účet** → [`AccountError::FieldCurrencyMismatch`]
//!   (žiadna implicitná konverzia — D-35 konvertuje explicitne a raz).

use core::fmt;

use rust_decimal::Decimal;

use crate::account::Account;
use crate::error::AccountError;
use crate::money::Money;

/// Čerpanie kreditného limitu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Utilization {
    /// Účet nemá nastavený limit — čerpanie nie je uplatniteľné.
    NoLimit,
    /// Limit je nastavený na nulu. Pomer nie je definovaný; **nezavádzame**
    /// hodnotou 0 ani nekonečnom.
    ZeroLimit,
    /// Pomer čerpania `čerpanie / limit` ako presný `Decimal`.
    /// 0 = nečerpané, 1 = vyčerpané naplno, > 1 = prekročené.
    Ratio(Decimal),
}

impl Utilization {
    /// Podiel pre zobrazenie (0..=1 a viac). `None` pre `NoLimit`/`ZeroLimit`.
    pub fn ratio(&self) -> Option<Decimal> {
        match self {
            Utilization::Ratio(r) => Some(*r),
            _ => None,
        }
    }

    pub fn is_over_drawn(&self) -> bool {
        matches!(self, Utilization::Ratio(r) if *r > Decimal::ONE)
    }
}

impl fmt::Display for Utilization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Utilization::NoLimit => write!(f, "bez limitu"),
            Utilization::ZeroLimit => write!(f, "limit 0 — čerpanie nie je definované"),
            Utilization::Ratio(r) => write!(f, "čerpanie {r}"),
        }
    }
}

/// Čerpanie limitu voči zostatku.
///
/// Kladný zostatok = nečerpané (`Ratio(0)`). Záporný zostatok = čerpané v
/// objeme `−balance`. Limit aj zostatok musia byť v mene účtu.
pub fn utilization(account: &Account, balance: &Money) -> Result<Utilization, AccountError> {
    if !balance.currency.is_same(&account.currency) {
        return Err(AccountError::FieldCurrencyMismatch {
            account: account.id,
            field: "balance",
            expected: account.currency.code.clone(),
            got: balance.currency.code.clone(),
        });
    }
    let Some(limit) = account.credit.limit.as_ref() else {
        return Ok(Utilization::NoLimit);
    };
    if !limit.currency.is_same(&account.currency) {
        return Err(AccountError::FieldCurrencyMismatch {
            account: account.id,
            field: "credit_limit",
            expected: account.currency.code.clone(),
            got: limit.currency.code.clone(),
        });
    }
    if limit.amount_minor == 0 {
        return Ok(Utilization::ZeroLimit);
    }
    // limit > 0 (záporný limit odmieta validácia CreditLine).
    let drawn_minor = match balance.amount_minor {
        v if v < 0 => v.checked_neg().ok_or(AccountError::Overflow)?,
        _ => 0,
    };
    let ratio = Decimal::from(drawn_minor)
        .checked_div(Decimal::from(limit.amount_minor))
        .ok_or(AccountError::Overflow)?;
    Ok(Utilization::Ratio(ratio))
}

/// Výstraha: zostatok pod minimálnou hranicou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortfall {
    pub balance: Money,
    pub minimum: Money,
    /// O koľko chýba do hranice (kladné).
    pub missing: Money,
}

/// Výstraha: prekročený kreditný limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overage {
    pub balance: Money,
    pub limit: Money,
    /// O koľko je nad limitom (kladné).
    pub over: Money,
}

/// Výstrahy k zostatku. Žiadne `Vec` — dve pevné položky, takže poradie
/// nemôže nikdy závisieť od zoradenia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceAlerts {
    pub below_minimum: Option<Shortfall>,
    pub over_credit_limit: Option<Overage>,
}

impl BalanceAlerts {
    pub fn is_empty(&self) -> bool {
        self.below_minimum.is_none() && self.over_credit_limit.is_none()
    }

    pub fn alert_count(&self) -> usize {
        usize::from(self.below_minimum.is_some()) + usize::from(self.over_credit_limit.is_some())
    }
}

/// Vypočítaj výstrahy pre zostatok.
///
/// `minimum_balance` smie byť záporný (kreditná karta), limit nie.
/// Hranice: nulový limit → žiadne prekročenie nikdy nenastane (nemôže byť
/// „nad nulou“ pri nezápornom zostatku; pri zápornom zostatku je limit 0
/// prekročený o celý objem čerpania — to je správne, nie delenie nulou).
pub fn balance_alerts(account: &Account, balance: &Money) -> Result<BalanceAlerts, AccountError> {
    if !balance.currency.is_same(&account.currency) {
        return Err(AccountError::FieldCurrencyMismatch {
            account: account.id,
            field: "balance",
            expected: account.currency.code.clone(),
            got: balance.currency.code.clone(),
        });
    }
    let below_minimum = match account.credit.minimum_balance.as_ref() {
        None => None,
        Some(min) => {
            if !min.currency.is_same(&account.currency) {
                return Err(AccountError::FieldCurrencyMismatch {
                    account: account.id,
                    field: "minimum_balance",
                    expected: account.currency.code.clone(),
                    got: min.currency.code.clone(),
                });
            }
            if balance.amount_minor >= min.amount_minor {
                None
            } else {
                let missing = min
                    .amount_minor
                    .checked_sub(balance.amount_minor)
                    .ok_or(AccountError::Overflow)?;
                Some(Shortfall {
                    balance: balance.clone(),
                    minimum: min.clone(),
                    missing: Money::new(missing, account.currency.clone()),
                })
            }
        }
    };
    let over_credit_limit = match account.credit.limit.as_ref() {
        None => None,
        Some(limit) => {
            if !limit.currency.is_same(&account.currency) {
                return Err(AccountError::FieldCurrencyMismatch {
                    account: account.id,
                    field: "credit_limit",
                    expected: account.currency.code.clone(),
                    got: limit.currency.code.clone(),
                });
            }
            // Limit je strop súvahy: zostatok nesmie klesnúť pod −limit.
            let floor = limit.amount_minor.checked_neg().ok_or(AccountError::Overflow)?;
            if balance.amount_minor >= floor {
                None
            } else {
                let over = floor
                    .checked_sub(balance.amount_minor)
                    .ok_or(AccountError::Overflow)?;
                Some(Overage {
                    balance: balance.clone(),
                    limit: limit.clone(),
                    over: Money::new(over, account.currency.clone()),
                })
            }
        }
    };
    Ok(BalanceAlerts {
        below_minimum,
        over_credit_limit,
    })
}
