//! Identifikátory domény účtov (MYHSN-78 / F18c).
//!
//! **ID nesie operácia, nie uzol** (rozhodnutie D-35, doc 968): uzol ani
//! doména nič nevygenerujú sami. Identifikátory sem prichádzajú zvonku ako
//! súčasť operácie a doména ich len kontroluje (duplicita → chyba).
//! Vďaka tomu je `(stav, operácia) → stav` čistá deterministická funkcia:
//! dva nezávislé prechody toho istého logu dajú identický výsledok.

use core::fmt;

/// Identifikátor účtu. Prichádza s operáciou [`crate::AccountOpKind::CreateAccount`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccountId(pub u64);

/// Identifikátor knihy (účetníctva). Doména F18c pracuje s jednou knihou
/// naraz; názov účtu je unikátny **v rámci knihy**, preto je kniha súčasťou
/// chybového hlásenia aj normálneho kľúča.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BookId(pub u64);

/// Identifikátor transakcie. V F18c sa **nepoužíva na zápis** — transakcie
/// sú až F18d (MYHSN-79). Slúži len na to, aby čítací pohľad
/// ([`crate::Posting`]) bol identifikovateľný a testy mohli ukázať, ktorá
/// položka kam patrí.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TxId(pub u64);

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "A{}", self.0)
    }
}

impl fmt::Display for BookId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "B{}", self.0)
    }
}

impl fmt::Display for TxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "T{}", self.0)
    }
}

// --- investície (MYHSN-87 / F18l) -------------------------------------------
//
// Rovnaké pravidlo ako vyššie: doména nič nevygeneruje. ID prichádza s
// operáciou a doména len odmietne duplicitu.

/// Identifikátor akcie (cenného papiera).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StockId(pub u64);

/// Identifikátor LOTu — jedného nákupu. Doc 1018 §2.12: »„LOT pre každý
/// nákup.“« LOT je záznam pre históriu **aj** spotrebná jednotka: pod
/// FIFO (rozhodnutie #4840) sa náklad pri predaji odoberá po vrstvách
/// nadobudnutia a vrstva nákupu nesie práve tento LOT — pozri
/// [`crate::portfolio`] a `stock::Layer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LotId(pub u64);

/// Identifikátor obchodu (nákup, predaj, prevod, peňažný pohyb).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TradeId(pub u64);

impl fmt::Display for StockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "S{}", self.0)
    }
}

impl fmt::Display for LotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "L{}", self.0)
    }
}

impl fmt::Display for TradeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TR{}", self.0)
    }
}

/// Identifikátor majetku (MYHSN-86 / F18k). Prichádza s operáciou
/// [`crate::AssetOpKind::CreateAsset`] — doména nič negeneruje (D-35).
/// Prefix `AST`, lebo `A` už nesie [`AccountId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(pub u64);

/// Identifikátor väzby majetok ↔ transakcia. Prichádza s operáciou
/// [`crate::AssetOpKind::LinkTxn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkId(pub u64);

impl fmt::Display for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AST{}", self.0)
    }
}

impl fmt::Display for LinkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LNK{}", self.0)
    }
}

/// Identifikátor kategórie (MYHSN-80 / F18e). Prichádza s operáciou
/// [`crate::CategoryOpKind::Create`] — doména nič negeneruje (D-35). Prefix
/// `CAT`, lebo `C` voľné nie je: `A` nesie účet, `AST` majetok.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CategoryId(pub u64);

impl fmt::Display for CategoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CAT{}", self.0)
    }
}

/// Identifikátor príjemca (MYHSN-80 / F18e). Prichádza s operáciou
/// [`crate::PayeeOpKind::Create`] — doména nič negeneruje (D-35).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PayeeId(pub u64);

impl fmt::Display for PayeeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PAY{}", self.0)
    }
}
