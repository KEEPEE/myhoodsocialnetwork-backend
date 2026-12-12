//! Investície: akcie, LOTy, obchody a peňažný denník (MYHSN-87 / F18l).
//!
//! # Rozsah tohto modulu
//!
//! F18l je **čisto doménová vrstva**, rovnako ako F18c pred ňou: žiadny
//! I/O, žiadne `fin_*` tabuľky, žiadne REST/WS, žiadne serde. Tabuľky
//! `fin_stock`, `fin_trade`, `fin_price` (doc 1018 §3.3) a write-path
//! patria F18a (item 52) — rovnako ako `Posting` a transakcie patria F18d
//! (MYHSN-79). Dôvod, prečo sa to drží oddelene, nie je estetika:
//! rebuild-test v CI (doc 1018 §3.1) sa dá robiť nad doménou bez
//! databázy, a ak by doména poznala SQLite, rebuild by sa dal pomýliť
//! s dotazom.
//!
//! # Model podľa doc 1018 §2.12
//!
//! »„Investičný účet (broker/burza) → **akcie/LOTy**; **peňažný denník
//! (cash ledger)** investičného účtu.“«
//! »„Obchody: **nákup** (NET = brutto + provízia), **predaj** (NET =
//! brutto − provízia), prevod ako kapitálový pohyb; dividendy ako bežné
//! transakcie v investičnom účte; provízie aj samostatne.“«
//!
//! Z toho priamo vyplývajú tri veci, ktoré tu sú a tri, ktoré tu nie sú:
//!
//! - **LOT pre každý nákup** — nákup vytvorí [`Lot`] s kusmi, cenou za
//!   kus, províziou a čistou sumou. LOT sa nikdy nemení.
//! - **Valuačná metóda je FIFO — rozhodnutie riaditeľa #4840 (WI 350).**
//!   Pôvodná veta dok 1018 §2.12 („CSV popisky v 1.9.3“) smerovala k
//!   priemernej cene a doména ju tak aj implementovala, kým #4840
//!   rozhodnutie uzatvoril: realizovaný náklad sa odoberá **po vrstvách
//!   nadobudnutia od najstaršej** (vrstva nákupu nesie LOT, vrstva prevodu
//!   LOT nemá — `Transfer` ho nenesie a DDL `fin_trade` ho pri transfere
//!   zakazuje). LOT je dôkazový záznam aj spotrebná jednotka naraz. Nie je
//!   to detail: FIFO a priemerná cena dávajú **rôzne čísla** v tom istom
//!   logu, a preto test `fifo_bere_naklad_z_prveho_nakupu` pinuje číslo.
//! - **Dividenda nie je obchod s kusmi.** Je to peňažný pohyb v účte
//!   ([`CashEffect::Dividend`]), kusy sa ňou nemenia — presne podľa vety
//!   „dividendy ako bežné transakcie v investičnom účte“.
//! - **Netto nákupu je brutto + provízia** a stáva sa súčasťou nákladu;
//!   **netto predaja je brutto − provízia**. Provízia sa nestrkáva do
//!   ceny za kus, lebo spec chce, aby sa dala ukázať samostatne.
//!
//! # Čo tu zámerne nie je
//!
//! - **Online ceny.** Doc 1018 §2.12: »„u nás voliteľný poskytovateľ …
//!   default ručne“« a §9 Q2 je otvorená otázka. Doména preto pozná len
//!   [`PriceSource::Provider`] ako štítok zdroja; žiadny HTTP, žiadna
//!   dependency.
//! - **Export akcií (1.9.3)** a reporty — to je čítacia vrstva F18n/F18o.
//! - **Konverzia mien.** Akcia patrí pod účet a má jeho menu. Miešať menu
//!   v jednom obchode je [`InvestmentError::CurrencyMismatch`], nie
//!   automatický prevod (checklist C3: prevod sa robí vedome a raz).

use crate::account::Account;
use crate::account_type::AccountType;
use crate::book::{AccountBook, OpEnvelope};
use crate::currency::Currency;
use crate::error::InvestmentError;
use crate::ids::{BookId, LotId, StockId, TradeId};
use crate::money::Money;
use crate::price::{
    check_price, check_units, PriceRecord, PriceSource, MAX_SYMBOL_CHARS,
};
use crate::rate::Date;
use rust_decimal::Decimal;

/// Najviac znakov názvu akcie.
pub const MAX_STOCK_NAME_CHARS: usize = 200;

/// Druh peňažného pohybu v peňažnom denníku investičného účtu.
///
/// Oddelené od obchodov s kusmi preto, lebo spec rozlišuje „obchody“ a
/// „bežné transakcie v investičnom účte“ — a kusy sa dividendou meniť
/// nemajú.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CashEffect {
    /// Vklad do investičného účtu.
    Deposit,
    /// Výber z investičného účtu.
    Withdrawal,
    /// Dividenda — doc 1018 §2.12: »„dividendy ako bežné transakcie v
    /// investičnom účte“«.
    Dividend,
    /// Poplatok účtu (nie provízia obchodu — tá je súčasťou obchodu).
    Fee,
}

impl CashEffect {
    /// Strojový kód (REST/SQL), predloha `AssetType::as_str()`. WI 350:
    /// DDL `fin_trade.trade_type` nesie **túto** abecedu pre peňažné pohyby
    /// (D-37 — DDL nesmie niesť vlastný zoznam; test
    /// `wi350_ddl_kody_sedia_s_doménou` pinuje, že sedí).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            CashEffect::Deposit => "deposit",
            CashEffect::Withdrawal => "withdrawal",
            CashEffect::Dividend => "dividend",
            CashEffect::Fee => "fee",
        }
    }

    /// Všetky efekty v poradí, pre testy a pre DDL-abecedu (predloha
    /// `AssetType::ALL`).
    pub const ALL: [CashEffect; 4] = [
        CashEffect::Deposit,
        CashEffect::Withdrawal,
        CashEffect::Dividend,
        CashEffect::Fee,
    ];
}

/// Akcia (cenný papier) v knihe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stock {
    pub id: StockId,
    pub book: BookId,
    pub name: String,
    /// Obchodný symbol, napr. `APC.AX` (doc 1018 §2.12). Voliteľný —
    /// drobné emisie ho nemusia mať.
    pub symbol: Option<String>,
    /// Účet, pod ktorý akcia patrí. Musí byť investičný; overuje sa pri
    /// vytvorení aj pri každom obchode, lebo účet sa medzitým môže
    /// uzavrieť alebo uzamknúť výpisom.
    pub account: crate::ids::AccountId,
    pub notes: Option<String>,
    /// Dátum vzniku priniesla operácia, nikdy `now()`.
    pub opened: Date,
    pub closed: bool,
}

/// Jeden nákup = jeden LOT. LOT sa po vytvorení **nemění**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lot {
    pub id: LotId,
    pub stock: StockId,
    pub date: Date,
    pub units: Decimal,
    /// Hrubá cena za kus v menu účtu.
    pub unit_price: Decimal,
    /// `kusy × cena za kus`, zaokrúhlené **raz**.
    pub gross: Money,
    pub commission: Money,
    /// Netto zaplatené: `gross + commission` (doc 1018 §2.12).
    pub net: Money,
}

/// Poloha v akcii — kusy a **zvyšný základ nákladu**.
///
/// `cost_total` je suma, ktorú akcia „stála“ (netto nákupy plus prevzatý
/// náklad z prevodov), teda základ, voči ktorému sa počíta
/// nerealizovaný a realizovaný zisk. Pod polohou ležia FIFO vrstvy
/// (`Layer`), ktoré držia, z ktorých nadobudnutí zvyšné kusy pochádzajú
/// (rozhodnutie #4840); `cost_total` je ich súčet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub stock: StockId,
    pub units: Decimal,
    pub cost_total: Money,
}

/// FIFO vrstva nadobudnutia (rozhodnutie riaditeľa #4840, WI 350).
///
/// Nákup prináša vrstvu s LOTom, prevod vrstvu **bez LOTu** — `Transfer`
/// LOT nenesie a transfer vetva `CHECK` v `fin_trade` ho zakazuje. Predaj
/// aj prevod z akcie von konzumujú vrstvy od najstaršej (podľa dátumu
/// nadobudnutia, pri rovnakom dátume podľa poradia v logu). `units` a
/// `cost` sú **zvyšné**: čiastočná spotreba zaokrúhli podiel nákladu
/// **raz**, úplná spotreba vrstvy vezme jej zvyšok presne — preto súčet
/// odobraných nákladov pri úplnej likvidácii presne sedí (konzerváciu
/// meria property test `naklad_sa_pri_uplnej_likvidacii_vyberie_presne`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layer {
    stock: StockId,
    date: Date,
    lot: Option<LotId>,
    units: Decimal,
    cost: Money,
}

/// Realizovaný zisk z jedného predaja.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealizedGain {
    pub trade: TradeId,
    pub stock: StockId,
    pub date: Date,
    pub units: Decimal,
    /// `kusy × cena za kus`, zaokrúhlené raz.
    pub gross: Money,
    pub commission: Money,
    /// `gross − commission`.
    pub proceeds: Money,
    /// Podiel priemerneho nákladu, ktorý predaj vybral.
    pub cost_removed: Money,
    /// `proceeds − cost_removed`.
    pub gain: Money,
}

/// Peňažný pohyb v denníku investičného účtu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashEntry {
    pub trade: TradeId,
    pub stock: StockId,
    pub date: Date,
    pub effect: CashEffect,
    /// Kladná suma; smer určuje [`CashEffect`].
    pub amount: Money,
}

/// Operácia investícií. Dátum obchodu nesie **operácia**, nie uzol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvestmentOpKind {
    /// Založí akciu pod investičný účet.
    CreateStock {
        stock: StockId,
        account: crate::ids::AccountId,
        name: String,
        symbol: Option<String>,
        notes: Option<String>,
    },
    CloseStock {
        stock: StockId,
    },
    ReopenStock {
        stock: StockId,
    },
    /// Zmazanie akcie je povolené len vtedy, ak nemá žiadne kusy ani
    /// obchody — inak by zmazanie vymazalo históriu z logu.
    DeleteStock {
        stock: StockId,
    },
    Buy {
        trade: TradeId,
        lot: LotId,
        stock: StockId,
        date: Date,
        units: Decimal,
        unit_price: Decimal,
        commission: Money,
    },
    Sell {
        trade: TradeId,
        stock: StockId,
        date: Date,
        units: Decimal,
        unit_price: Decimal,
        commission: Money,
    },
    /// Prevod kusov medzi akciami ako kapitálový pohyb: náklad sa prenáša
    /// **FIFO vrstvami** zdrojovej akcie (rozhodnutie #4840), žiadna
    /// provízia, žiadny zisk. V cieľovej akcii vzniká vrstva **bez LOTu** —
    /// operácia LOT nenesie a DDL `fin_trade` ho pri transfere zakazuje.
    Transfer {
        trade: TradeId,
        from: StockId,
        to: StockId,
        date: Date,
        units: Decimal,
    },
    /// Pridá bod cenovej histórie. Neprepisuje — duplicita je chyba.
    SetPrice {
        stock: StockId,
        date: Date,
        price: Decimal,
        source: PriceSource,
    },
    /// Peňažný pohyb v účte (dividenda, vklad, výber, poplatok).
    Cash {
        trade: TradeId,
        stock: StockId,
        date: Date,
        effect: CashEffect,
        amount: Money,
    },
}

/// Operácia = obálka (op_id, čas, kniha) + zámer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvestmentOp {
    pub envelope: OpEnvelope,
    pub kind: InvestmentOpKind,
}

impl InvestmentOp {
    pub fn new(envelope: OpEnvelope, kind: InvestmentOpKind) -> Self {
        Self { envelope, kind }
    }
}

/// Kniha investícií. `(stav, operácia) → stav` — čistá funkcia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvestmentBook {
    id: BookId,
    stocks: Vec<Stock>,
    lots: Vec<Lot>,
    positions: Vec<Position>,
    /// FIFO vrstvy nadobudnutia (rozhodnutie #4840). Poradie je poradie
    /// v logu — deterministické bez zoraďovania; FIFO rebríček sa triedi
    /// stabilne podľa dátumu, takže rovnaký log dá vždy tú istú spotrebu.
    layers: Vec<Layer>,
    prices: Vec<PriceRecord>,
    cash: Vec<CashEntry>,
    realized: Vec<RealizedGain>,
    /// Všetky obchodné ID, ktoré už boli použité. Idempotencia na úrovni
    /// domény: rovnaké `TradeId` sa nesmie aplikovať dvakári, aj keby
    /// `op_id` bolo rôzne. (F18a pridá `fin_applied_op`, toto je jej
    /// doménový náprotivok — bez neho by dvojité aplikovanie logu dalo
    /// dvojité nákupy.)
    trade_ids: Vec<TradeId>,
    last_op_id: Option<u64>,
}

impl InvestmentBook {
    pub fn new(id: BookId) -> Self {
        Self {
            id,
            stocks: Vec::new(),
            lots: Vec::new(),
            positions: Vec::new(),
            layers: Vec::new(),
            prices: Vec::new(),
            cash: Vec::new(),
            realized: Vec::new(),
            trade_ids: Vec::new(),
            last_op_id: None,
        }
    }

    pub fn id(&self) -> BookId {
        self.id
    }
    pub fn stocks(&self) -> &[Stock] {
        &self.stocks
    }
    pub fn lots(&self) -> &[Lot] {
        &self.lots
    }
    pub fn positions(&self) -> &[Position] {
        &self.positions
    }
    pub fn prices(&self) -> &[PriceRecord] {
        &self.prices
    }
    pub fn cash(&self) -> &[CashEntry] {
        &self.cash
    }
    pub fn realized(&self) -> &[RealizedGain] {
        &self.realized
    }
    pub fn last_op_id(&self) -> Option<u64> {
        self.last_op_id
    }

    pub fn stock(&self, stock: StockId) -> Option<&Stock> {
        self.stocks.iter().find(|s| s.id == stock)
    }

    pub fn position(&self, stock: StockId) -> Option<&Position> {
        self.positions.iter().find(|p| p.stock == stock)
    }

    /// Kusy držané v akcii. Bez polohy je to nula, nie chyba — akcia môže
    /// existovať pred prvým nákupom.
    pub fn units_held(&self, stock: StockId) -> Decimal {
        self.position(stock)
            .map(|p| p.units)
            .unwrap_or(Decimal::ZERO)
    }

    /// Aplikuje jednu operáciu a vráti **nový** stav. Pôvodný ostáva
    /// nedotknutý — dva nezávislé prechody toho istého logu sú potom
    /// porovnateľné doslova.
    pub fn apply(&self, op: &InvestmentOp, accounts: &AccountBook) -> Result<InvestmentBook, InvestmentError> {
        let mut next = self.clone();
        next.apply_mut(op, accounts)?;
        Ok(next)
    }

    /// Aplikuje log operácií naraz. Zlyhanie ktorejkoľvek operácie
    /// nechať knihu nedotknutú je zodpovednosť volajúceho (F18a to robí
    /// v jednej SQLite transakcii).
    pub fn apply_all(
        &self,
        ops: &[InvestmentOp],
        accounts: &AccountBook,
    ) -> Result<InvestmentBook, InvestmentError> {
        let mut acc = self.clone();
        for op in ops {
            acc = acc.apply(op, accounts)?;
        }
        Ok(acc)
    }

    /// Kanonický textový výpis celého stavu. Slúži na kontrolný súčet
    /// rebuildu (doc 1018 §3.1: »„log od nuly → kontrolný súčet projekcie
    /// == živá projekcia“«). Poradie je poradie v logu, nie hash mapa —
    /// preto je deterministické bez akéhokoľvek zoraďovania.
    pub fn canonical_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("book={}\n", self.id));
        for s in &self.stocks {
            out.push_str(&format!(
                "stock {}|{}|{}|{}|{}\n",
                s.id,
                s.account,
                s.name,
                s.symbol.clone().unwrap_or_default(),
                if s.closed { "z" } else { "o" }
            ));
        }
        for l in &self.lots {
            out.push_str(&format!(
                "lot {}|{}|{}|{}|{}|{}\n",
                l.id,
                l.stock,
                l.date,
                l.units.normalize(),
                l.unit_price.normalize(),
                l.net.amount_minor
            ));
        }
        for p in &self.positions {
            out.push_str(&format!(
                "pos {}|{}|{}\n",
                p.stock,
                p.units.normalize(),
                p.cost_total.amount_minor
            ));
        }
        for pr in &self.prices {
            out.push_str(&format!("price {}|{}|{}\n", pr.stock, pr.date, pr.to_text()));
        }
        for c in &self.cash {
            out.push_str(&format!(
                "cash {}|{}|{}|{:?}|{}\n",
                c.trade, c.stock, c.date, c.effect, c.amount.amount_minor
            ));
        }
        for r in &self.realized {
            out.push_str(&format!(
                "gain {}|{}|{}|{}|{}\n",
                r.trade, r.stock, r.date, r.units.normalize(), r.gain.amount_minor
            ));
        }
        out
    }

    // --- implementácia ------------------------------------------------------

    fn apply_mut(&mut self, op: &InvestmentOp, accounts: &AccountBook) -> Result<(), InvestmentError> {
        if op.envelope.book != self.id {
            return Err(InvestmentError::BookMismatch {
                expected: self.id,
                got: op.envelope.book,
            });
        }
        if let Some(previous) = self.last_op_id {
            if op.envelope.op_id <= previous {
                return Err(InvestmentError::NonMonotonicOp {
                    previous,
                    got: op.envelope.op_id,
                });
            }
        }

        match &op.kind {
            InvestmentOpKind::CreateStock {
                stock,
                account,
                name,
                symbol,
                notes,
            } => {
                if self.stocks.iter().any(|s| s.id == *stock) {
                    return Err(InvestmentError::StockIdTaken {
                        book: self.id,
                        stock: *stock,
                    });
                }
                let name = clean_text(name, MAX_STOCK_NAME_CHARS, "nazov")?;
                let symbol = match symbol.as_deref() {
                    None | Some("") => None,
                    Some(raw) => {
                        let s = raw.trim();
                        if s.is_empty() {
                            // symbol, po orezaní prázdny, znamená „nemám
                            // symbol“ — nie „mám symbol prázdny reťazec“.
                            // Rozdiel sa ukáže v UI a v exportoch.
                            None
                        } else {
                            if s.chars().count() > MAX_SYMBOL_CHARS {
                                return Err(InvestmentError::SymbolTooLong {
                                    got: s.chars().count(),
                                    max: MAX_SYMBOL_CHARS,
                                });
                            }
                            if s.chars().any(|c| c.is_control()) {
                                return Err(InvestmentError::FieldControlChars { field: "symbol" });
                            }
                            Some(s.to_string())
                        }
                    }
                };
                let notes = match notes.as_deref() {
                    None | Some("") => None,
                    Some(s) => Some(s.trim().to_string()),
                };
                // Účet musí existovať, byť otvorený a byť investičný.
                let acc = accounts
                    .account(*account)
                    .ok_or(InvestmentError::UnknownAccount {
                        book: self.id,
                        account: *account,
                    })?;
                if !matches!(acc.account_type(), AccountType::Investment) {
                    return Err(InvestmentError::NotInvestmentAccount {
                        account: *account,
                        account_type: acc.account_type().key(),
                    });
                }
                self.stocks.push(Stock {
                    id: *stock,
                    book: self.id,
                    name,
                    symbol,
                    account: *account,
                    notes,
                    opened: op.envelope.at,
                    closed: false,
                });
            }
            InvestmentOpKind::CloseStock { stock } => {
                let s = self.stock_mut(*stock)?;
                s.closed = true;
            }
            InvestmentOpKind::ReopenStock { stock } => {
                let s = self.stock_mut(*stock)?;
                s.closed = false;
            }
            InvestmentOpKind::DeleteStock { stock } => {
                let records = self.lots.iter().filter(|l| l.stock == *stock).count()
                    + self.cash.iter().filter(|c| c.stock == *stock).count()
                    + self.realized.iter().filter(|r| r.stock == *stock).count();
                if records > 0 {
                    // Akcia má históriu — zmazať ju by znamenalo vymazať
                    // časť logu, nie vrátiť stav pred operáciu.
                    return Err(InvestmentError::StockHasHistory {
                        stock: *stock,
                        records,
                    });
                }
                let before = self.stocks.len();
                self.stocks.retain(|s| s.id != *stock);
                self.positions.retain(|p| p.stock != *stock);
                self.prices.retain(|p| p.stock != *stock);
                if self.stocks.len() == before {
                    return Err(InvestmentError::UnknownStock {
                        book: self.id,
                        stock: *stock,
                    });
                }
            }
            InvestmentOpKind::Buy {
                trade,
                lot,
                stock,
                date,
                units,
                unit_price,
                commission,
            } => {
                self.ensure_trade_id(*trade)?;
                check_units(*units)?;
                check_price(*unit_price)?;
                if commission.amount_minor < 0 {
                    return Err(InvestmentError::NegativeCommission {
                        value: commission.clone(),
                    });
                }
                let account_id = self.open_stock_account(*stock)?;
                let acc = self.ensure_account_writable(accounts, account_id, *date)?;
                let currency = acc.currency.clone();
                if commission.currency != currency {
                    return Err(InvestmentError::CurrencyMismatch {
                        expected: currency.code.clone(),
                        got: commission.currency.code.clone(),
                    });
                }
                let gross = money_from_units_price(*units, *unit_price, &currency)?;
                let net = gross
                    .checked_add(commission)
                    .map_err(|_| InvestmentError::Overflow)?;
                if self.lots.iter().any(|l| l.id == *lot) {
                    return Err(InvestmentError::LotIdTaken {
                        book: self.id,
                        lot: *lot,
                    });
                }
                self.lots.push(Lot {
                    id: *lot,
                    stock: *stock,
                    date: *date,
                    units: *units,
                    unit_price: unit_price.normalize(),
                    gross: gross.clone(),
                    commission: commission.clone(),
                    net: net.clone(),
                });
                let pos = self.position_mut(*stock, &currency)?;
                pos.units = pos
                    .units
                    .checked_add(*units)
                    .ok_or(InvestmentError::DecimalOverflow)?;
                pos.cost_total = pos
                    .cost_total
                    .checked_add(&net)
                    .map_err(|_| InvestmentError::Overflow)?;
                // FIFO vrstva nákupu (#4840): LOT je jej dôkazový kľúč,
                // `net` je jej náklad. Vrstva sa pridáva za všetky, čo
                // log priniesol doteraz — poradie v logu je deterministické.
                self.layers.push(Layer {
                    stock: *stock,
                    date: *date,
                    lot: Some(*lot),
                    units: *units,
                    cost: net,
                });
            }
            InvestmentOpKind::Sell {
                trade,
                stock,
                date,
                units,
                unit_price,
                commission,
            } => {
                self.ensure_trade_id(*trade)?;
                check_units(*units)?;
                check_price(*unit_price)?;
                if commission.amount_minor < 0 {
                    return Err(InvestmentError::NegativeCommission {
                        value: commission.clone(),
                    });
                }
                let account_id = self.open_stock_account(*stock)?;
                let acc = self.ensure_account_writable(accounts, account_id, *date)?;
                let currency = acc.currency.clone();
                if commission.currency != currency {
                    return Err(InvestmentError::CurrencyMismatch {
                        expected: currency.code.clone(),
                        got: commission.currency.code.clone(),
                    });
                }
                let held = self.units_held(*stock);
                if *units > held {
                    return Err(InvestmentError::OverSold {
                        stock: *stock,
                        requested: *units,
                        held,
                    });
                }
                let gross = money_from_units_price(*units, *unit_price, &currency)?;
                let proceeds = gross
                    .checked_sub(commission)
                    .map_err(|_| InvestmentError::Overflow)?;
                let cost_removed = self.consume_fifo(*stock, *units)?;
                let gain = proceeds
                    .checked_sub(&cost_removed)
                    .map_err(|_| InvestmentError::Overflow)?;
                self.realized.push(RealizedGain {
                    trade: *trade,
                    stock: *stock,
                    date: *date,
                    units: *units,
                    gross: gross.clone(),
                    commission: commission.clone(),
                    proceeds,
                    cost_removed: cost_removed.clone(),
                    gain,
                });
                let pos = self.position_mut(*stock, &currency)?;
                pos.units = pos
                    .units
                    .checked_sub(*units)
                    .ok_or(InvestmentError::DecimalOverflow)?;
                // Náklad sa musí **obrať** spolu s kusmi. Keby ostal,
                // ďalší predaj by počítal náklad nad kusmi, ktoré už
                // neexistujú, a súčet realizovaných ziskov by nesedel
                // s rozdielom výnosov a nákladov.
                pos.cost_total = pos
                    .cost_total
                    .checked_sub(&cost_removed)
                    .map_err(|_| InvestmentError::Overflow)?;
            }
            InvestmentOpKind::Transfer {
                trade,
                from,
                to,
                date,
                units,
            } => {
                self.ensure_trade_id(*trade)?;
                check_units(*units)?;
                if from == to {
                    return Err(InvestmentError::TransferSameStock { stock: *from });
                }
                let (acc_from, acc_to) = {
                    let acct_from = self.open_stock_account(*from)?;
                    let acct_to = self.open_stock_account(*to)?;
                    let a_from = self.ensure_account_writable(accounts, acct_from, *date)?;
                    let a_to = self.ensure_account_writable(accounts, acct_to, *date)?;
                    (a_from.currency.clone(), a_to.currency.clone())
                };
                if acc_from != acc_to {
                    // Prevod medzi menami by vyžadoval kurz a vedomé
                    // zaokrúhlenie; to je F18n, nie tichá konverzia.
                    return Err(InvestmentError::CurrencyMismatch {
                        expected: acc_from.code.clone(),
                        got: acc_to.code.clone(),
                    });
                }
                let held = self.units_held(*from);
                if *units > held {
                    return Err(InvestmentError::OverSold {
                        stock: *from,
                        requested: *units,
                        held,
                    });
                }
                let moved_cost = self.consume_fifo(*from, *units)?;
                {
                    let src = self.position_mut(*from, &acc_from)?;
                    src.units = src
                        .units
                        .checked_sub(*units)
                        .ok_or(InvestmentError::DecimalOverflow)?;
                    // Náklad sa presúva, nenecháva — inak by zdrojová
                    // akcia niesla náklad za kusy, ktoré už nemá.
                    src.cost_total = src
                        .cost_total
                        .checked_sub(&moved_cost)
                        .map_err(|_| InvestmentError::Overflow)?;
                }
                let dst = self.position_mut(*to, &acc_from)?;
                dst.units = dst
                    .units
                    .checked_add(*units)
                    .ok_or(InvestmentError::DecimalOverflow)?;
                dst.cost_total = dst
                    .cost_total
                    .checked_add(&moved_cost)
                    .map_err(|_| InvestmentError::Overflow)?;
                // V cieľovej akcii vzniká FIFO vrstva **bez LOTu** —
                // transfer LOT nenesie (doména ani DDL ho neumožňujú).
                self.layers.push(Layer {
                    stock: *to,
                    date: *date,
                    lot: None,
                    units: *units,
                    cost: moved_cost,
                });
            }
            InvestmentOpKind::SetPrice {
                stock,
                date,
                price,
                source,
            } => {
                if self.stock(*stock).is_none() {
                    return Err(InvestmentError::UnknownStock {
                        book: self.id,
                        stock: *stock,
                    });
                }
                if self
                    .prices
                    .iter()
                    .any(|p| p.stock == *stock && p.date == *date)
                {
                    return Err(InvestmentError::DuplicatePriceDate {
                        stock: *stock,
                        date: *date,
                    });
                }
                self.prices.push(PriceRecord::new(*stock, *date, *price, *source)?);
            }
            InvestmentOpKind::Cash {
                trade,
                stock,
                date,
                effect,
                amount,
            } => {
                self.ensure_trade_id(*trade)?;
                if amount.amount_minor < 0 {
                    return Err(InvestmentError::NegativeCommission {
                        value: amount.clone(),
                    });
                }
                // Pri peňažnom pohybe sa **nevyžaduje**, aby akcia bola
                // otvorená: dividendu alebo vyrovnanie môže prísť aj po
                // stiahnutí emisie. Vyžaduje sa len, že akcia existuje a
                // účet je zapisovateľný.
                let account_id = self.stock(*stock).ok_or(InvestmentError::UnknownStock {
                    book: self.id,
                    stock: *stock,
                })?;
                let account_id = account_id.account;
                let acc = self.ensure_account_writable(accounts, account_id, *date)?;
                if amount.currency != acc.currency {
                    return Err(InvestmentError::CurrencyMismatch {
                        expected: acc.currency.code.clone(),
                        got: amount.currency.code.clone(),
                    });
                }
                self.cash.push(CashEntry {
                    trade: *trade,
                    stock: *stock,
                    date: *date,
                    effect: *effect,
                    amount: amount.clone(),
                });
            }
        }
        // Obchodné ID sa registruje až **po** úspešnej aplikácii — chyba
        // nesmie v stave zanechať stopu.
        let used_trade = match &op.kind {
            InvestmentOpKind::Buy { trade, .. }
            | InvestmentOpKind::Sell { trade, .. }
            | InvestmentOpKind::Transfer { trade, .. }
            | InvestmentOpKind::Cash { trade, .. } => Some(*trade),
            InvestmentOpKind::CreateStock { .. }
            | InvestmentOpKind::CloseStock { .. }
            | InvestmentOpKind::ReopenStock { .. }
            | InvestmentOpKind::DeleteStock { .. }
            | InvestmentOpKind::SetPrice { .. } => None,
        };
        if let Some(t) = used_trade {
            self.trade_ids.push(t);
        }
        self.last_op_id = Some(op.envelope.op_id);
        Ok(())
    }

    fn stock_mut(&mut self, stock: StockId) -> Result<&mut Stock, InvestmentError> {
        self.stocks
            .iter_mut()
            .find(|s| s.id == stock)
            .ok_or(InvestmentError::UnknownStock {
                book: self.id,
                stock,
            })
    }

    fn position_mut(
        &mut self,
        stock: StockId,
        currency: &Currency,
    ) -> Result<&mut Position, InvestmentError> {
        if !self.positions.iter().any(|p| p.stock == stock) {
            self.positions.push(Position {
                stock,
                units: Decimal::ZERO,
                cost_total: Money::zero(currency.clone()),
            });
        }
        Ok(self
            .positions
            .iter_mut()
            .find(|p| p.stock == stock)
            .expect("poloha prave vytvorena"))
    }

    fn ensure_trade_id(&self, trade: TradeId) -> Result<(), InvestmentError> {
        if self.trade_ids.contains(&trade) {
            return Err(InvestmentError::TradeIdTaken {
                book: self.id,
                trade,
            });
        }
        Ok(())
    }

    /// Účet musí existovať, byť otvorený a nesmie mať uzamknutý výpis
    /// pred dátumom obchodu. Používa rovnakú invariantu ako F18c
    /// ([`AccountBook::ensure_postings_writable`]), aby investičný obchod
    /// nemohol obísť zámok výpisu.
    fn ensure_account_writable<'a>(
        &self,
        accounts: &'a AccountBook,
        account: crate::ids::AccountId,
        on: Date,
    ) -> Result<&'a Account, InvestmentError> {
        let acc = accounts
            .account(account)
            .ok_or(InvestmentError::UnknownAccount {
                book: self.id,
                account,
            })?;
        if !acc.status.is_open() {
            return Err(InvestmentError::AccountClosed { account });
        }
        accounts
            .ensure_postings_writable(account, on)
            .map_err(|e| match e {
                crate::error::AccountError::StatementLocked {
                    account,
                    on,
                    lock_date,
                } => InvestmentError::StatementLocked {
                    account,
                    on,
                    lock_date,
                },
                _ => InvestmentError::UnknownAccount {
                    book: self.id,
                    account,
                },
            })?;
        Ok(acc)
    }

    /// Nájde akciu, overí, že nie je zatvorená, a vráti jej účet.
    /// Rozdelené od `ensure_account_writable` preto, lebo inak by
    /// požičaný `&Stock` blokoval mutáciu stavu v tej istej operácii.
    fn open_stock_account(&self, stock: StockId) -> Result<crate::ids::AccountId, InvestmentError> {
        let st = self.stock(stock).ok_or(InvestmentError::UnknownStock {
            book: self.id,
            stock,
        })?;
        if st.closed {
            return Err(InvestmentError::StockClosed { stock });
        }
        Ok(st.account)
    }

    /// **FIFO spotreba (rozhodnutie #4840):** odoberie `units` kusov z
    /// najstarších vrstiev akcie a vráti súčet odobraných nákladov.
    /// Poradie: dátum nadobudnutia, pri rovnakom dátume poradie v logu
    /// (stabilné triedenie indexov). Čiastočná spotreba vrstvy zaokrúhli
    /// jej podiel **raz** (`Money::from_decimal_rounded` — jediné
    /// zaokrúhlenie v doméne); úplná spotreba vrstvy vezme jej zvyšok
    /// **presne**. Úplná vetva nie je dekorácia: bez nej by zaokrúhlenie
    /// čiastočných podielov strácalo zvyšky a konzervácia nákladu pri
    /// úplnej likvidácii by nesedela — mutačný test by odstránenie vetvy
    /// odhalil v `ciastocne_predaje_vyberu_naklad_presne_a_bez_zvysku`
    /// aj v property teste `naklad_sa_pri_uplnej_likvidacii_vyberie_presne`.
    ///
    /// Volajúci už overil `units <= units_held`, a súčet vrstiev je
    /// invariantne rovný `units_held` (nákup, predaj aj prevod siahajú na
    /// obe miesta rovnakým kusom). Zvyšok po nasýtení je preto defensívna
    /// poistka proti porušeniu invariantu, nie vetva pre klientov.
    fn consume_fifo(&mut self, stock: StockId, units: Decimal) -> Result<Money, InvestmentError> {
        let mut order: Vec<usize> = (0..self.layers.len())
            .filter(|&i| self.layers[i].stock == stock && !self.layers[i].units.is_zero())
            .collect();
        order.sort_by_key(|&i| self.layers[i].date);
        let mut to_take = units;
        let mut total: Option<Money> = None;
        for i in order {
            if to_take.is_zero() {
                break;
            }
            let take = if to_take < self.layers[i].units {
                to_take
            } else {
                self.layers[i].units
            };
            let share = if take == self.layers[i].units {
                self.layers[i].cost.clone()
            } else {
                let value = self
                    .layers[i]
                    .cost
                    .to_decimal()
                    .checked_mul(take)
                    .and_then(|v| v.checked_div(self.layers[i].units))
                    .ok_or(InvestmentError::DecimalOverflow)?;
                Money::from_decimal_rounded(value, &self.layers[i].cost.currency)
                    .map_err(|_| InvestmentError::Overflow)?
            };
            self.layers[i].units = self.layers[i]
                .units
                .checked_sub(take)
                .ok_or(InvestmentError::DecimalOverflow)?;
            self.layers[i].cost = self.layers[i]
                .cost
                .checked_sub(&share)
                .map_err(|_| InvestmentError::Overflow)?;
            total = Some(match total {
                None => share,
                Some(acc) => acc.checked_add(&share).map_err(|_| InvestmentError::Overflow)?,
            });
            to_take = to_take
                .checked_sub(take)
                .ok_or(InvestmentError::DecimalOverflow)?;
        }
        // **WI 428 — nit z review: komentár, nie zmena kódu.** Tieto dve
        // vetvy nie sú pretečenie čísla. `to_take` tu zostal nenulový, keď
        // **vrstvy nestačili** (kusov bolo viac, ako akcia drží), a `total`
        // je `None`, keď akcia nemá ani jednu vrstvu — oboje je
        // nedostatočný podklad, nie aritmetika, a meno `Overflow` to
        // nepomenúva. Dnes je táto vetva nedosiahnuteľná: volajúci overuje
        // `units <= units_held` (`Sell` :653, `Transfer` :721) a súčet
        // vrstiev je invariantne rovný `units_held`, takže ju nepokrýva ani
        // mutačný test. Vlastný kód (`InsufficientLayers`) by sedel, ale
        // pridal by člena do abecedy `InvestmentError` — o tej rozhoduje
        // vlastník, nie táto karta. Kým sa chyba nezačne surfacovať, nie je
        // čo meniť; tento komentár ju aspoň nemenuje ako aritmetiku.
        if !to_take.is_zero() {
            return Err(InvestmentError::Overflow);
        }
        total.ok_or(InvestmentError::Overflow)
    }
}

/// `kusy × cena za kus` → peniaze, zaokrúhlené **raz** (D-35, checklist C4).
///
/// Žiadne medziprepočty, žiadne `.round()`, žiadny float. `Decimal` drží
/// súčin presne a `from_decimal_rounded` zaokrúhli naposledy.
///
/// **WI 350:** `pub` — uzol (`crates/node`, modul `finance::investments`)
/// počíta `gross_minor` pre `fin_trade` tou istou funkciou, nie kópiou
/// vzorca (D-37: jedna pravda o zaokrúhlení).
pub fn money_from_units_price(
    units: Decimal,
    price: Decimal,
    currency: &Currency,
) -> Result<Money, InvestmentError> {
    let product = units
        .checked_mul(price)
        .ok_or(InvestmentError::DecimalOverflow)?;
    Money::from_decimal_rounded(product, currency).map_err(|_| InvestmentError::Overflow)
}

fn clean_text(value: &str, max: usize, field: &'static str) -> Result<String, InvestmentError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(InvestmentError::EmptyName);
    }
    if trimmed.chars().count() > max {
        return Err(InvestmentError::NameTooLong {
            got: trimmed.chars().count(),
            max,
        });
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(InvestmentError::FieldControlChars { field });
    }
    Ok(trimmed.to_string())
}
