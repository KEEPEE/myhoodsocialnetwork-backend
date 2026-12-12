//! Typy účtov (MYHSN-78 / F18c).
//!
//! Sedem bežných vstavaných typov (Hotovosť, Bežný, Kreditná karta, Úver,
//! Termínovaný, Investičný, Majetkový) plus **historický typ `Shares`**
//! (len import starých dát — doc 1018 §2.3) plus **vlastné typy** — vlastný
//! názov, ikona a názov sekcie, do ktorej sa účet zoskupuje.
//!
//! # Hranica historického typu (doc 1018 §2.3, položka M)
//! `Shares` existuje, aby prežil import starých dát, ale **novým účtom
//! vytvorený byť nemôže**. Hranica je jediné miesto v kóde:
//! [`crate::AccountDraft::build`] (bežná cesta `CreateAccount`) historické
//! typy odmietne [`crate::AccountError::HistoricalTypeNotAllowed`],
//! zatiaľ čo [`crate::AccountOpKind::ImportAccount`] →
//! `AccountDraft::build_for_import` ich prijme. Predikát
//! [`AccountType::is_historical`] je jediná pravda o tom, čo je historický
//! typ; testy `shares_is_historical_and_rejected_by_regular_creation` a
//! `shares_account_enters_the_book_only_through_the_import_operation`
//! kryjú obe strany hranice.
//!
//! # Nemennosť typu je invariant, nie komentár
//! `AccountType` sa nedá zmeniť žiadnym setterom: pole je v [`crate::Account`]
//! súkromné a jediná cesta, ako ho nastaviť, je [`crate::AccountDraft`] pri
//! zakladaní. Akákoľvek operácia, ktorá typ mení, vráti
//! [`crate::AccountError::TypeImmutable`] — a to aj operácia
//! [`crate::AccountOpKind::ChangeAccountType`], ktorá existuje práve preto,
//! aby odtiaľ volajúci dostal chybu a nie tiché ignorovanie.

use core::fmt;

use crate::error::AccountError;

/// Limit dĺžky názvu vlastného typu účtu.
pub const MAX_CUSTOM_TYPE_NAME_CHARS: usize = 100;
/// Limit dĺžky názvu sekcie (zoskupenie v navigátore).
pub const MAX_SECTION_NAME_CHARS: usize = 100;

/// Vlastný typ účtu: názov + sekcia pre zoskupenie + ikona.
///
/// Názov a sekcia sú povinné (prázdne → [`AccountError::CustomTypeIncomplete`],
/// nie tichý fallback na „Iné“ — tichý fallback by zmizol rozdiel medzi
/// „účet bez sekcie“ a „sekcia pojmenovaná prázdnym reťazcom“).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CustomAccountType {
    name: String,
    section: String,
    icon: Option<String>,
}

impl CustomAccountType {
    pub fn new(name: &str, section: &str, icon: Option<&str>) -> Result<Self, AccountError> {
        let name = name.trim();
        let section = section.trim();
        if name.is_empty() {
            return Err(AccountError::CustomTypeIncomplete { missing: "name" });
        }
        if section.is_empty() {
            return Err(AccountError::CustomTypeIncomplete { missing: "section" });
        }
        if name.chars().count() > MAX_CUSTOM_TYPE_NAME_CHARS {
            return Err(AccountError::FieldTooLong {
                field: "custom_type_name",
                got: name.chars().count(),
                max: MAX_CUSTOM_TYPE_NAME_CHARS,
            });
        }
        if section.chars().count() > MAX_SECTION_NAME_CHARS {
            return Err(AccountError::FieldTooLong {
                field: "custom_type_section",
                got: section.chars().count(),
                max: MAX_SECTION_NAME_CHARS,
            });
        }
        let icon = icon.map(str::trim).filter(|s| !s.is_empty());
        if let Some(icon) = icon {
            if icon.chars().count() > crate::account::MAX_ICON_CHARS {
                return Err(AccountError::FieldTooLong {
                    field: "icon",
                    got: icon.chars().count(),
                    max: crate::account::MAX_ICON_CHARS,
                });
            }
        }
        Ok(CustomAccountType {
            name: name.to_string(),
            section: section.to_string(),
            icon: icon.map(str::to_string),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn section(&self) -> &str {
        &self.section
    }

    pub fn icon(&self) -> Option<&str> {
        self.icon.as_deref()
    }
}

/// Typ účtu. Sedem bežných vstavaných, jeden historický (`Shares`) a vlastný.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AccountType {
    /// Hotovosť
    Cash,
    /// Bežný účet
    Checking,
    /// Kreditná karta
    CreditCard,
    /// Úver
    Loan,
    /// Termínovaný vklad
    TermDeposit,
    /// Investičný účet
    Investment,
    /// Majetok
    Asset,
    /// **Historický typ „Shares“** (doc 1018 §2.3, položka M): existuje len
    /// pre import starých dát. Bežné založenie účtu ho odmieta
    /// ([`crate::AccountError::HistoricalTypeNotAllowed`]); prijíma ho len
    /// operácia [`crate::AccountOpKind::ImportAccount`]. Je to bežný
    /// vstavaný typ pre všetky ostatné operácie: group key, label, ikona
    /// aj nemennosť typu sa naň vzťahujú rovnako ako na sedem bežných.
    Shares,
    /// Vlastný typ (názov, sekcia pre zoskupenie, ikona).
    Custom(CustomAccountType),
}

impl AccountType {
    /// **Kanonický kľúč typu** — stabilný, ASCII, porovnateľný doslova.
    /// Používa sa v chybovom hlásení [`AccountError::TypeImmutable`], aby
    /// test dal porovnať bez závislosti od prekladu labelu.
    pub fn key(&self) -> String {
        match self {
            AccountType::Cash => "cash".to_string(),
            AccountType::Checking => "checking".to_string(),
            AccountType::CreditCard => "credit_card".to_string(),
            AccountType::Loan => "loan".to_string(),
            AccountType::TermDeposit => "term_deposit".to_string(),
            AccountType::Investment => "investment".to_string(),
            AccountType::Asset => "asset".to_string(),
            AccountType::Shares => "shares".to_string(),
            AccountType::Custom(c) => format!("custom:{}", c.name().to_lowercase()),
        }
    }

    /// Zobrazovací názov (slovensky pre vstavané, vlastný názov pre Custom).
    pub fn label(&self) -> String {
        match self {
            AccountType::Cash => "Hotovosť".to_string(),
            AccountType::Checking => "Bežný".to_string(),
            AccountType::CreditCard => "Kreditná karta".to_string(),
            AccountType::Loan => "Úver".to_string(),
            AccountType::TermDeposit => "Termínovaný".to_string(),
            AccountType::Investment => "Investičný".to_string(),
            AccountType::Asset => "Majetkový".to_string(),
            // Specifikácia (doc 1018 §2.3) tento typ menuje „Shares“;
            // slovenský ekvivalent typu je „Podiely“. To, že je historický,
            // nesie predikát is_historical() — label je čistý názov typu,
            // aby group_title() a Display zostali deterministické a
            // round-trip-safe (kľúč „shares“ ↔ text „builtin:shares“).
            AccountType::Shares => "Podiely".to_string(),
            AccountType::Custom(c) => c.name().to_string(),
        }
    }

    /// Zobrazovací názov **skupiny**: pri vlastných typoch názov sekcie
    /// (v pôvodných veľkých písmenách, tak ako ho autor napísal), pri
    /// vstavaných label typu.
    pub fn group_title(&self) -> String {
        match self {
            AccountType::Custom(c) => c.section().to_string(),
            other => other.label(),
        }
    }

    /// Ikona typu: vlastný typ má svoju, vstavané žiadnu (UI vrstva F18a
    /// si mapuje vstavané typy na svoje ikony).
    pub fn icon(&self) -> Option<&str> {
        match self {
            AccountType::Custom(c) => c.icon(),
            _ => None,
        }
    }

    /// **Kľúč zoskupenia** pre navigátora. Vstavané typy tvoria vlastnú
    /// skupinu; vlastné typy sa zoskupujú podľa **názvu sekcie**, takže
    /// viacero vlastných typov môže sedieť v jednej sekcii.
    pub fn group_key(&self) -> GroupKey {
        match self {
            AccountType::Custom(c) => GroupKey::Section(c.section().to_lowercase()),
            other => GroupKey::Builtin(other.key()),
        }
    }

    /// Typ, kde kreditný limit a minimálna splátka dávajú zmysel.
    /// Doména to nepoužíva ako podmienku (limit povolí na ktoromkoľvek
    /// účte — napr. povolené prečerpanie bežného účtu), len to exposeuje
    /// pre UI, aby vedelo, kde limit ponúknuť.
    pub fn is_credit_like(&self) -> bool {
        matches!(self, AccountType::CreditCard | AccountType::Loan)
    }

    /// **Historické typy** (zatiaľ len `Shares`) sa nesmú objaviť pri
    /// bežnom zakladaní účtu — existujú len pre import starých dát
    /// (doc 1018 §2.3). Toto je jediná pravda o historicite; hranicu
    /// vynucuje [`crate::AccountDraft::build`] (odmietnutie) a
    /// [`crate::AccountOpKind::ImportAccount`] (prijatie).
    pub fn is_historical(&self) -> bool {
        matches!(self, AccountType::Shares)
    }
}

impl fmt::Display for AccountType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Skupina v navigátore. `Ord` je úmyselný — deterministické zoradenie
/// skupín nikdy nezávisí od poradie vkladania ani od hash-mapy.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GroupKey {
    /// Vstavaný typ; hodnota = [`AccountType::key`].
    Builtin(String),
    /// Sekcia vlastných typov; hodnota = normalizovaný názov sekcie.
    Section(String),
}

impl GroupKey {
    /// Textový kľúč pre nastavenia navigátora (poradie, zbalenie).
    pub fn to_text(&self) -> String {
        match self {
            GroupKey::Builtin(k) => format!("builtin:{k}"),
            GroupKey::Section(s) => format!("section:{s}"),
        }
    }

    /// Z textového kľúča. `None` pre formát mimo `builtin:` / `section:`.
    pub fn from_text(text: &str) -> Option<Self> {
        if let Some(k) = text.strip_prefix("builtin:") {
            return Some(GroupKey::Builtin(k.to_string()));
        }
        if let Some(s) = text.strip_prefix("section:") {
            return Some(GroupKey::Section(s.to_string()));
        }
        None
    }
}

impl fmt::Display for GroupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}
