//! Majetok (MYHSN-86 / F18k) — čistá doménová vrstva.
//!
//! Doc 1018 §2.11 (Majetok) definuje tri veci: typy majetku, spôsob zmeny
//! hodnoty a prepojenie s transakciami. Všetko ostatné je **rozhodnutie** a
//! každé je tu menované, aby sa dalo prepísať v ADR a nie v kóde.
//!
//! # Rozhodnutie 1 — hodnota je časový rad, nie stĺpec
//!
//! Majetok si nepamätá „aktuálnu hodnotu“. Pamätá **základ** (hodnota +
//! dátum ukotvenia), **politiku** precenenia a **radu ručných precenení**.
//! Hodnota k dátumu sa počíta ([`project_value`]). Dôvod je D-35: rebuild z
//! logu musí dať identický výsledok a dashboard (§2.13) zobrazuje majetok
//! k rôznym dátumom. Detaily a pravidlo celých rokov sú v [`crate::valuation`].
//!
//! # Rozhodnutie 2 — typy majetku sú pevný enum
//!
//! §2.11 vymenúva sedem typov a §2.3 výslovne povoľuje „vlastné typy
//! **účtov**“ (MMEX 1.9.3). To, že §2.3 vlastné typy menuje a §2.11 nie,
//! beriem ako zámerný rozdiel: majetok má sedem typov, žiadne vlastné.
//! Ak sa to zmení, mení sa toto rozhodnutie, nie len kód.
//!
//! # Rozhodnutie 3 — mena majetku je jeho vlastná, viazaná na účet
//!
//! §2.11 dáva majetku pole „mena“. Ak je majetok naviazaný na majetkový
//! účet, **mena sa musia rovnať** ([`AssetError::CurrencyMismatch`]) —
//! inak by ten istý majetok mal dve sumy v dvoch menách a žiadne pravidlo,
//! ktorá je pravdivá. Prepočet mena→mena je úloha reportov (F18n), nie
//! domény majetku.
//!
//! # Rozhodnutie 4 — väzba na transakciu je ID, nie kontrola existencie
//!
//! §2.11: „transakcie prepojené s majetkom (nákup, predaj, úprava)“.
//! Transakcie sú až F18d (MYHSN-79), preto doména **nemôže** overiť, že
//! `TxId` existuje. Overuje to, čo sa overiť dá: identifikátor väzby je
//! unikátny, väzba patrí do knihy, cyklus životného cyklu je legálny
//! (jeden nákup, jeden predaj). Chýbajúca kontrola je hranica, nie chyba.
//!
//! # Rozhodnutie 5 — ručné precenenie nepíše transakciu
//!
//! MMEX 1.9.1 robí ručné precenenie ako „self transfer“. To je jeho
//! implementačná pomôcka, nie polia modelu: prevod medzi dvoma účtami
//! nevystihne, prečo sa hodnota zmenila. Ručné precenenie je preto
//! samostatná operácia [`AssetOpKind::Revalue`] s dátumom a novou hodnotou.
//! Ak F18d bude chcieť k preceneniu aj transakciu, pridá sa väzba
//! ([`AssetOpKind::LinkTxn`] s [`LinkKind::Adjustment`]) — nie duplikát.

use crate::account::{clean_text, name_key, validate_name};
use crate::book::OpEnvelope;
use crate::currency::Currency;
use crate::error::AssetError;
use crate::ids::{AccountId, AssetId, BookId, LinkId, TxId};
use crate::money::Money;
use crate::rate::Date;
use crate::valuation::{project_value, RevaluationPolicy, Valuation, ValuationError};
use crate::{AccountBook, AccountType};

/// Dĺžka názvu majetku. Rovnaká ako u účtov (F18c), aby sa dva zoznamy
/// v jednom UI nelámali inak.
pub const MAX_ASSET_NAME_CHARS: usize = 200;

/// Dĺžka poznámky majetku.
pub const MAX_ASSET_NOTES_CHARS: usize = 2_000;

/// Typ majetku podľa doc 1018 §2.11. **Pevný enum** — pozri rozhodnutie 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetType {
    RealEstate,
    Vehicle,
    Household,
    Art,
    Jewellery,
    Cash,
    Other,
}

impl AssetType {
    /// Strojový kód (REST/SQL).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AssetType::RealEstate => "real_estate",
            AssetType::Vehicle => "vehicle",
            AssetType::Household => "household",
            AssetType::Art => "art",
            AssetType::Jewellery => "jewellery",
            AssetType::Cash => "cash",
            AssetType::Other => "other",
        }
    }

    /// Popis v slovenčine pre UI (polia zostávajú v kóde anglicky).
    #[must_use]
    pub fn label_sk(self) -> &'static str {
        match self {
            AssetType::RealEstate => "Nehnuteľnosť",
            AssetType::Vehicle => "Auto",
            AssetType::Household => "Domácnosť",
            AssetType::Art => "Umenie",
            AssetType::Jewellery => "Šperky",
            AssetType::Cash => "Hotovosť",
            AssetType::Other => "Iné",
        }
    }

    #[must_use]
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(AssetType::RealEstate),
            1 => Some(AssetType::Vehicle),
            2 => Some(AssetType::Household),
            3 => Some(AssetType::Art),
            4 => Some(AssetType::Jewellery),
            5 => Some(AssetType::Cash),
            6 => Some(AssetType::Other),
            _ => None,
        }
    }

    /// Všetky typy v poradí, pre testy a pre UI select.
    pub const ALL: [AssetType; 7] = [
        AssetType::RealEstate,
        AssetType::Vehicle,
        AssetType::Household,
        AssetType::Art,
        AssetType::Jewellery,
        AssetType::Cash,
        AssetType::Other,
    ];
}

impl std::str::FromStr for AssetType {
    type Err = AssetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        AssetType::ALL
            .into_iter()
            .find(|t| t.as_str() == s)
            .ok_or(AssetError::UnknownAssetType {
                value: s.to_string(),
            })
    }
}

/// Otvorený / zatvorený majetok (§2.11: „stav otvorený/zatvorený“).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetStatus {
    Open,
    Closed,
}

impl AssetStatus {
    #[must_use]
    pub fn is_open(self) -> bool {
        matches!(self, AssetStatus::Open)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AssetStatus::Open => "open",
            AssetStatus::Closed => "closed",
        }
    }
}

/// Druh prepojenia majetku s transakciou (§2.11: nákup, predaj, úprava;
/// „alebo ako prevod“).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// Nákup majetku — jeden na majetok.
    Purchase,
    /// Predaj majetku — jeden na majetok.
    Sale,
    /// Úprava hodnoty (spolu s ručným precenením, ak k nemu chce klient
    /// aj doklad).
    Adjustment,
    /// Prevod (napr. majetok presunutý medzi účtami).
    Transfer,
}

impl LinkKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Purchase => "purchase",
            LinkKind::Sale => "sale",
            LinkKind::Adjustment => "adjustment",
            LinkKind::Transfer => "transfer",
        }
    }

    /// Nákup aj predaj sú v životnom cykle práve raz.
    #[must_use]
    pub fn is_lifecycle(self) -> bool {
        matches!(self, LinkKind::Purchase | LinkKind::Sale)
    }
}

/// Väzba majetok ↔ transakcia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetLink {
    pub id: LinkId,
    pub asset: AssetId,
    pub txn: TxId,
    pub kind: LinkKind,
    /// Dátum väzby prichádza s operáciou, nie z hodín uzla.
    pub on: Date,
}

/// Majetok.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub id: AssetId,
    pub book: BookId,
    pub name: String,
    pub asset_type: AssetType,
    pub status: AssetStatus,
    pub currency: Currency,
    /// Základ projekcie: hodnota platná od `anchor` (počiatočná hodnota,
    /// alebo výsledok posledného ručného precenenia).
    pub value: Money,
    pub anchor: Date,
    /// Dátum začiatku (§2.11 „dátum začiatku“).
    pub opened: Date,
    pub closed_on: Option<Date>,
    /// Majetkový účet (§2.3 „Majetkový (Asset)“), voliteľný.
    pub account: Option<AccountId>,
    pub policy: RevaluationPolicy,
    pub notes: String,
}

impl Asset {
    /// Hodnota, ktorá sa má projektovať: po zatvorení sa hodnota **zamrazí**
    /// k dátumu zatvorenia. Rozhodnutie: zatvorený majetok ďalej
    /// nezhodnocuje ani neznehodnocuje — inak by sa v reportoch menil
    /// majetok, ktorý už nevlastníme.
    #[must_use]
    pub fn effective_anchor_end(&self, as_of: Date) -> Date {
        match self.closed_on {
            Some(closed) if as_of > closed => closed,
            _ => as_of,
        }
    }
}

/// Nový majetok. ID aj dátum prináša operácia (D-35).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetDraft {
    pub id: AssetId,
    pub name: String,
    pub asset_type: AssetType,
    pub currency: Currency,
    pub value: Money,
    pub opened: Date,
    pub account: Option<AccountId>,
    pub policy: RevaluationPolicy,
    pub notes: String,
}

/// Zmena majetku.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetOpKind {
    CreateAsset {
        draft: AssetDraft,
    },
    Rename {
        asset: AssetId,
        name: String,
    },
    SetPolicy {
        asset: AssetId,
        policy: RevaluationPolicy,
    },
    /// Priradenie / odobrenie majetkového účtu.
    AttachAccount {
        asset: AssetId,
        account: Option<AccountId>,
    },
    /// Ručné precenenie (§2.11). Nastaví nový základ a nové ukotvenie.
    Revalue {
        asset: AssetId,
        on: Date,
        value: Money,
    },
    Close {
        asset: AssetId,
        on: Date,
    },
    Reopen {
        asset: AssetId,
    },
    Delete {
        asset: AssetId,
    },
    LinkTxn {
        link: LinkId,
        asset: AssetId,
        txn: TxId,
        kind: LinkKind,
        on: Date,
    },
    UnlinkTxn {
        link: LinkId,
    },
}

/// Operácia nad majetkom: obálka (čas, ID, kniha) + zámerná zmena.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetOp {
    pub envelope: OpEnvelope,
    pub kind: AssetOpKind,
}

impl AssetOp {
    #[must_use]
    pub fn new(envelope: OpEnvelope, kind: AssetOpKind) -> Self {
        Self { envelope, kind }
    }
}

/// Kniha majetku. Doména pracuje s jednou knihou naraz, ako F18c.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetBook {
    pub id: BookId,
    assets: Vec<Asset>,
    links: Vec<AssetLink>,
    last_op: Option<u64>,
}

impl AssetBook {
    #[must_use]
    pub fn new(id: BookId) -> Self {
        Self {
            id,
            assets: Vec::new(),
            links: Vec::new(),
            last_op: None,
        }
    }

    /// **WI 407 (read bridge):** kniha zostavená z uložených riadkov, nie z
    /// operácií. Replay operácií ([`Self::apply`]) je write-cesta — potrebuje
    /// `AccountBook` a znova spúšťa brány (majetkový účet, mena). Čítacia
    /// cesta uzla (dashboard net-worth) brány neopakuje: riadky už bránou
    /// aj `CHECK`-mi v DDL prešli pri zápise, a doména **nepozná kôš** —
    /// množinu „živý majetok“ (#4581) vyberá uzol pred zavolaním tohto
    /// konstruktora. Konštruktor preto nič nevaliduje a nemaľuje: je to
    /// šev, nie pravidlo. `links` a `last_op` zostávajú prázdne —
    /// [`Self::net_worth`] ani [`Self::value_at`] ich nepotrebujú.
    #[must_use]
    pub fn with_assets(id: BookId, assets: Vec<Asset>) -> Self {
        Self {
            id,
            assets,
            links: Vec::new(),
            last_op: None,
        }
    }

    #[must_use]
    pub fn assets(&self) -> &[Asset] {
        &self.assets
    }

    #[must_use]
    pub fn asset(&self, asset: AssetId) -> Option<&Asset> {
        self.assets.iter().find(|a| a.id == asset)
    }

    #[must_use]
    pub fn find_by_name(&self, name: &str) -> Option<&Asset> {
        let key = name_key(name);
        self.assets.iter().find(|a| name_key(&a.name) == key)
    }

    #[must_use]
    pub fn links(&self) -> &[AssetLink] {
        &self.links
    }

    #[must_use]
    pub fn links_for(&self, asset: AssetId) -> Vec<&AssetLink> {
        self.links.iter().filter(|l| l.asset == asset).collect()
    }

    #[must_use]
    pub fn asset_count(&self) -> usize {
        self.assets.len()
    }

    #[must_use]
    pub fn last_op_id(&self) -> Option<u64> {
        self.last_op
    }

    /// Čistá funkcia `(stav, operácia) → stav`.
    pub fn apply(&self, op: &AssetOp, accounts: &AccountBook) -> Result<AssetBook, AssetError> {
        let mut next = self.clone();
        next.apply_mut(op, accounts)?;
        Ok(next)
    }

    /// Postupnosť operácií; pri zlyhaní povie, ktorá položka zlyhala.
    pub fn apply_all(
        &self,
        ops: &[AssetOp],
        accounts: &AccountBook,
    ) -> Result<AssetBook, ApplyAssetsError> {
        let mut next = self.clone();
        for (index, op) in ops.iter().enumerate() {
            next.apply_mut(op, accounts)
                .map_err(|e| ApplyAssetsError { index, source: e })?;
        }
        Ok(next)
    }

    /// Hodnota majetku k dátumu (projekcia, nie stĺpec).
    pub fn value_at(
        &self,
        asset: AssetId,
        as_of: Date,
    ) -> Result<Valuation, AssetValueError> {
        let a = self.asset(asset).ok_or(AssetValueError::UnknownAsset {
            book: self.id,
            asset,
        })?;
        let end = a.effective_anchor_end(as_of);
        project_value(&a.value, &a.policy, a.anchor, end).map_err(|e| match e {
            ValuationError::RateOutOfRange { rate } => AssetValueError::RateOutOfRange { rate },
            ValuationError::TooManyYears { years } => AssetValueError::TooManyYears { years },
            ValuationError::BeforeAnchor { anchor, as_of } => {
                AssetValueError::BeforeAnchor { anchor, as_of }
            }
            ValuationError::Overflow => AssetValueError::Overflow,
        })
    }

    /// Čisté imanie z majetku (§2.11: „hodnota sa započítava do čistého
    /// imania“). Sčítava **po menách**, nikdy naprieč menami — súčet
    /// 100 € a 100 Kč nie je 200 ničoho.
    ///
    /// **D-46 (rozhodnutie directora, 2026-11-20):** uzavretý majetok sa do
    /// **aktuálneho** čistého imania nezapočítava. V histórii sa ukazuje len
    /// do dátumu uzavretia, preto je hranica `as_of > closed_on` — na samom
    /// dátume uzavretia ešte započítaný je. Zamrazenie hodnoty
    /// ([`Asset::effective_anchor_end`]) je druhá polovica toho istého
    /// pravidla: do histórie pred uzavretím nesmie zasahovať rast ani pokles
    /// po uzavretí. Samotné zamrazenie bez tohto filtra by znamenalo, že
    /// majetok, ktorý už nevlastníme, ostáva v imaní navždy.
    #[must_use]
    pub fn net_worth(&self, as_of: Date) -> NetWorth {
        let mut totals: Vec<(Currency, Money)> = Vec::new();
        let mut floored = 0usize;
        let mut overflowed = 0usize;
        for a in &self.assets {
            if let Some(closed) = a.closed_on {
                if as_of > closed {
                    // D-46: po dátume uzavretia majetok v imaní nie je.
                    // Vynechávame ho skôr, než sa vôbec začíta — preto
                    // nesmie skončiť ani v `floored` / `overflowed`. Tie
                    // počítadlá priznávajú majetky, ktoré sa do súčtu
                    // *pokúšame* zaradiť, nie tie, ktoré doň nepatria.
                    continue;
                }
            }
            let end = a.effective_anchor_end(as_of);
            let Ok(v) = project_value(&a.value, &a.policy, a.anchor, end) else {
                // Projekcia zlyhala (pretečenie, príliš veľa rokov). Majetok
                // sa nevychytáva ticho — počítadlo ho priznáva v `overflowed`.
                overflowed += 1;
                continue;
            };
            if v.floored {
                floored += 1;
            }
            match totals.iter_mut().find(|(c, _)| *c == v.value.currency) {
                Some((_, sum)) => {
                    if let Ok(s) = sum.checked_add(&v.value) {
                        *sum = s;
                    } else {
                        overflowed += 1;
                    }
                }
                None => totals.push((v.value.currency.clone(), v.value.clone())),
            }
        }
        // Currency nie je Ord — zoradíme podľa ISO kódu, aby bol výstup
        // deterministický (dva prechody tou istou knihou dajú ten istý rad).
        totals.sort_by(|a, b| a.0.code.cmp(&b.0.code));
        NetWorth {
            as_of,
            totals_by_currency: totals,
            floored,
            overflowed,
        }
    }

    // --- implementácia ------------------------------------------------------

    fn apply_mut(&mut self, op: &AssetOp, accounts: &AccountBook) -> Result<(), AssetError> {
        if op.envelope.book != self.id {
            return Err(AssetError::BookMismatch {
                expected: self.id,
                got: op.envelope.book,
            });
        }
        if let Some(prev) = self.last_op {
            if op.envelope.op_id <= prev {
                return Err(AssetError::NonMonotonicOp {
                    previous: prev,
                    got: op.envelope.op_id,
                });
            }
        }

        match &op.kind {
            AssetOpKind::CreateAsset { draft } => self.create(draft, accounts)?,
            AssetOpKind::Rename { asset, name } => {
                let id = self.lookup(*asset)?;
                let clean = validate_name(name)?;
                self.assert_name_free(&clean, *asset)?;
                self.assets[id].name = clean;
            }
            AssetOpKind::SetPolicy { asset, policy } => {
                let id = self.lookup(*asset)?;
                if !RevaluationPolicy::rate_in_range(policy.annual_rate) {
                    return Err(AssetError::PolicyRateOutOfRange {
                        value: policy.annual_rate,
                    });
                }
                self.assets[id].policy = *policy;
            }
            AssetOpKind::AttachAccount { asset, account } => {
                let id = self.lookup(*asset)?;
                if let Some(acc) = account {
                    self.check_account(*asset, *acc, self.assets[id].currency.clone(), accounts)?;
                }
                self.assets[id].account = *account;
            }
            AssetOpKind::Revalue { asset, on, value } => {
                let id = self.lookup(*asset)?;
                let a = &self.assets[id];
                if let Some(closed) = a.closed_on {
                    if *on > closed {
                        return Err(AssetError::AssetClosed {
                            asset: *asset,
                            closed_on: closed,
                        });
                    }
                }
                if *on < a.opened {
                    return Err(AssetError::DateBeforeOpen {
                        asset: *asset,
                        opened: a.opened,
                        on: *on,
                    });
                }
                if value.currency != a.currency {
                    return Err(AssetError::CurrencyMismatch {
                        asset: *asset,
                        asset_currency: a.currency.clone(),
                        value_currency: value.currency.clone(),
                    });
                }
                if let Some(acc) = a.account {
                    accounts
                        .ensure_postings_writable(acc, *on)
                        .map_err(|_| AssetError::AccountNotWritable { asset: *asset })?;
                }
                let a = &mut self.assets[id];
                a.value = value.clone();
                a.anchor = *on;
            }
            AssetOpKind::Close { asset, on } => {
                let id = self.lookup(*asset)?;
                if !self.assets[id].status.is_open() {
                    return Err(AssetError::AlreadyClosed { asset: *asset });
                }
                if *on < self.assets[id].opened {
                    return Err(AssetError::DateBeforeOpen {
                        asset: *asset,
                        opened: self.assets[id].opened,
                        on: *on,
                    });
                }
                self.assets[id].status = AssetStatus::Closed;
                self.assets[id].closed_on = Some(*on);
            }
            AssetOpKind::Reopen { asset } => {
                let id = self.lookup(*asset)?;
                if self.assets[id].status.is_open() {
                    return Err(AssetError::AlreadyOpen { asset: *asset });
                }
                self.assets[id].status = AssetStatus::Open;
                self.assets[id].closed_on = None;
            }
            AssetOpKind::Delete { asset } => {
                let id = self.lookup(*asset)?;
                let held = self.links.iter().filter(|l| l.asset == *asset).count();
                if held > 0 {
                    return Err(AssetError::AssetHasHistory {
                        asset: *asset,
                        links: held,
                    });
                }
                self.assets.remove(id);
            }
            AssetOpKind::LinkTxn {
                link,
                asset,
                txn,
                kind,
                on,
            } => {
                let id = self.lookup(*asset)?;
                if self.links.iter().any(|l| l.id == *link) {
                    return Err(AssetError::DuplicateLink { link: *link });
                }
                if kind.is_lifecycle()
                    && self
                        .links
                        .iter()
                        .any(|l| l.asset == *asset && l.kind == *kind)
                {
                    return Err(AssetError::DuplicateLifecycleLink {
                        asset: *asset,
                        kind: *kind,
                    });
                }
                // Predaj zatvorí majetok: nemôže nastať skôr, ako začal.
                if *on < self.assets[id].opened {
                    return Err(AssetError::DateBeforeOpen {
                        asset: *asset,
                        opened: self.assets[id].opened,
                        on: *on,
                    });
                }
                self.links.push(AssetLink {
                    id: *link,
                    asset: *asset,
                    txn: *txn,
                    kind: *kind,
                    on: *on,
                });
            }
            AssetOpKind::UnlinkTxn { link } => {
                let pos = self
                    .links
                    .iter()
                    .position(|l| l.id == *link)
                    .ok_or(AssetError::UnknownLink { link: *link })?;
                self.links.remove(pos);
            }
        }

        self.last_op = Some(op.envelope.op_id);
        Ok(())
    }

    fn create(&mut self, draft: &AssetDraft, accounts: &AccountBook) -> Result<(), AssetError> {
        if self.asset(draft.id).is_some() {
            return Err(AssetError::AssetIdTaken {
                book: self.id,
                asset: draft.id,
            });
        }
        let name = validate_name(&draft.name)?;
        self.assert_name_free(&name, draft.id)?;
        if draft.value.currency != draft.currency {
            return Err(AssetError::CurrencyMismatch {
                asset: draft.id,
                asset_currency: draft.currency.clone(),
                value_currency: draft.value.currency.clone(),
            });
        }
        if !RevaluationPolicy::rate_in_range(draft.policy.annual_rate) {
            return Err(AssetError::PolicyRateOutOfRange {
                value: draft.policy.annual_rate,
            });
        }
        if let Some(acc) = draft.account {
            self.check_account(draft.id, acc, draft.currency.clone(), accounts)?;
        }
        let notes = clean_text("poznamka", &draft.notes, MAX_ASSET_NOTES_CHARS)?;
        // Poznámka sa validuje rovnakou disciplínou ako názov — príliš
        // dlhá poznámka odmietne celú operáciu, neodstrihne sa potajmice.
        self.assets.push(Asset {
            id: draft.id,
            book: self.id,
            name,
            asset_type: draft.asset_type,
            status: AssetStatus::Open,
            currency: draft.currency.clone(),
            value: draft.value.clone(),
            anchor: draft.opened,
            opened: draft.opened,
            closed_on: None,
            account: draft.account,
            policy: draft.policy,
            notes,
        });
        Ok(())
    }

    /// Účet musí existovať, musí to byť **majetkový** účet a jeho mena musí
    /// sedieť s menou majetku (rozhodnutie 3).
    fn check_account(
        &self,
        asset: AssetId,
        account: crate::ids::AccountId,
        currency: Currency,
        accounts: &AccountBook,
    ) -> Result<(), AssetError> {
        let acc = accounts.account(account).ok_or(AssetError::UnknownAccount {
            book: self.id,
            account,
        })?;
        if !matches!(acc.account_type(), AccountType::Asset) {
            return Err(AssetError::NotAssetAccount { account });
        }
        if acc.currency != currency {
            return Err(AssetError::AccountCurrencyMismatch {
                asset,
                account,
                asset_currency: currency,
                account_currency: acc.currency.clone(),
            });
        }
        Ok(())
    }

    fn lookup(&self, asset: AssetId) -> Result<usize, AssetError> {
        self.assets
            .iter()
            .position(|a| a.id == asset)
            .ok_or(AssetError::UnknownAsset {
                book: self.id,
                asset,
            })
    }

    fn assert_name_free(&self, name: &str, self_id: AssetId) -> Result<(), AssetError> {
        let key = name_key(name);
        for a in &self.assets {
            if name_key(&a.name) == key && a.id != self_id {
                return Err(AssetError::DuplicateName {
                    book: self.id,
                    name: name.to_string(),
                    taken_by: a.id,
                });
            }
        }
        Ok(())
    }
}

/// Zlyhanie postupu s indexom položky, ktorá zlyhala.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyAssetsError {
    pub index: usize,
    pub source: AssetError,
}

impl std::fmt::Display for ApplyAssetsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "operácia #{} zlyhala: {}",
            self.index,
            self.source
        )
    }
}

/// Čisté imanie z majetku, po menách.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetWorth {
    pub as_of: Date,
    pub totals_by_currency: Vec<(Currency, Money)>,
    /// Počet majetkov, ktorých projekcia bola podrezaná na nulu. Taký majetok
    /// **je v súčte**, len s hodnotou 0 — súčet nie je neúplný, len krátený.
    pub floored: usize,
    /// Počet majetkov, kde projekcia alebo sčítanie pretekli. Taký majetok do
    /// súčtu **nevstúpil** (alebo mu neprešlo sčítanie), teda zobrazený súčet
    /// je neúplný. Priznávame to otvorene — nie je to dôvod mlčať, že súčet
    /// je celý. Tieto dve čísla nie sú zameniteľné: hovoria o dvoch rôznych
    /// druhoch neúplnosti.
    pub overflowed: usize,
}

/// Chyby čítacieho pohľadu (projekcia hodnoty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetValueError {
    UnknownAsset { book: BookId, asset: AssetId },
    RateOutOfRange { rate: rust_decimal::Decimal },
    TooManyYears { years: i32 },
    BeforeAnchor { anchor: Date, as_of: Date },
    Overflow,
}
