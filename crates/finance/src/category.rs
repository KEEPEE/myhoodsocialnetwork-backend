//! Kategórie (MYHSN-80 / F18e) — **rez 1: vnorené kategórie**.
//!
//! Čistá doménová vrstva: žiadna perzistencia, žiadne `fin_*` tabuľky, žiadne
//! REST/WS. Rovnaký režim ako F18k (majetok) a F18l (investície), preto je
//! tento rez nezávislý od F18a (knihy, write-path) — do `crates/node` sa
//! nesiahá.
//!
//! # Materializovaná cesta (kľúčové rozhodnutie tohto rezu)
//!
//! Každá kategória nesie `path: Vec<CategoryId>` od korena po seba **vrátane**.
//! Dôsledok: podstrom sa nespúšťa rekurzívnym dotazom, ale **testom na prefix**
//! cesty. Presne to vyžaduje zadanie F18e („vnorené kategórie sa ukladajú ako
//! strom s materializovanou cestou, aby agregácia nedala rekurzívny dotaz“).
//!
//! Cena za to je explicitná: pri [`CategoryOpKind::Move`] sa musia prepísať
//! cesty celého presúvaného podstromu. Doména to robí a test to drží
//! (`move_prepocita_cesty_celeho_podstromu`). Pri perzistencii (až F18a/F18d)
//! je tá istá operácia UPDATE nad podmnožinou riadkov podľa prefixu — nie
//! rekurzia.
//!
//! Cesta uchováva **id**, nie názvy. Názvy sa môžu meniť a môžu obsahovať
//! odkazujúci znak (`Doprava:Palivo` je platný názov, nie dve kategórie),
//! preto zobrazenie stroma stavia [`CategoryTree::path_names`] zo zoznamu,
//! nikdy z reťazca pospájaného oddeľovačom.
//!
//! # Determinizmus (D-35)
//!
//! [`CategoryTree::apply`] je čistá funkcia `(stav, operácia) → stav`. ID aj
//! čas nesie operácia ([`OpEnvelope`]), doména nič negeneruje. Operácie musia
//! prichádzať s rastúcim `op_id` a z rovnakej knihy — inak [`CategoryError`].
//!
//! # Druh kategórie
//!
//! [`CategoryKind`] (výdavok / príjem) sa dedí: podradená kategória musí mať
//! ten istý druh ako rodič ([`CategoryError::KindMismatch`]). Bez tohto
//! pravidla by rozpočty (F18j) a reporty (F18n) miešali príjmy s výdavkami v
//! jednom podstrome a agregácia by bola bezvýznamná. Druh sa po založení
//! **nemenný** — zmena by prepísala históriu transakcií, ktoré na kategóriu
//! už odkazujú.
//!
//! # Strop hĺbky
//!
//! [`MAX_DEPTH`] je **naše** rozhodnutie, nie prevzaté z MMEX. Strom bez stropu
//! umožňuje patologické reťazce (jedna kategória pod jednou), ktoré predražujú
//! materializovanú cestu a v UI sa nedajú rozumné zobraziť. Hĺbka sa overuje
//! pri vytvorení aj pri presune — a pri presune sa overuje **celý podstrom**, nie len
//! presúvaný uzol, inak by presun posunul listy pod strop nepozorovane.
//!
//! # Clean-room
//!
//! Kód Money Manager Ex sme nečítali. Funkcia je prevzatá z manuálu a zo
//! zadania F18e, štruktúra domény z D-35.

use core::fmt;

use crate::account::name_key;
use crate::book::OpEnvelope;
use crate::error::CategoryError;
use crate::ids::{BookId, CategoryId};
use crate::rate::Date;

/// Najviac úrovní kategórií (koreňová kategória má hĺbku 1).
pub const MAX_DEPTH: usize = 10;

/// Druh kategórie. Dedí sa od rodiča.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CategoryKind {
    /// Kategória pre výdavky.
    Expense,
    /// Kategória pre príjmy.
    Income,
}

impl CategoryKind {
    /// Druh z kánonického názvu; nepoznaný názov → `None` (žiadne hádanie).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "expense" | "vydavok" | "výdavok" => Some(Self::Expense),
            "income" | "prijem" | "príjem" => Some(Self::Income),
            _ => None,
        }
    }
}

impl fmt::Display for CategoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expense => write!(f, "výdavok"),
            Self::Income => write!(f, "príjem"),
        }
    }
}

/// Kategória v strome. `path` obsahuje predkov od korena po seba vrátane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub id: CategoryId,
    pub parent: Option<CategoryId>,
    pub name: String,
    pub kind: CategoryKind,
    /// Materializovaná cesta: `[koreň, ..., rodič, self]`.
    pub path: Vec<CategoryId>,
}

impl Category {
    /// Hĺbka kategórie: koreň = 1.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.path.len()
    }

    /// Predkovia bez seba samého, od korena.
    #[must_use]
    pub fn ancestors(&self) -> &[CategoryId] {
        match self.path.split_last() {
            Some((_, rest)) => rest,
            None => &[],
        }
    }
}

/// Zadanie novej kategórie. ID prichádza zvonku (D-35).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryDraft {
    pub id: CategoryId,
    pub parent: Option<CategoryId>,
    pub name: String,
    pub kind: CategoryKind,
}

/// Zmena kategórií.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CategoryOpKind {
    Create(CategoryDraft),
    Rename {
        category: CategoryId,
        name: String,
    },
    /// Presun pod iného rodiča (`None` = koreň). Druh sa nemení — pod
    /// rodiča iného druhu presun nepustíme.
    Move {
        category: CategoryId,
        new_parent: Option<CategoryId>,
    },
    /// Vymazanie. Len list bez detí — mazanie so subtree by ticho stratilo
    /// transakcie, ktoré na potomkov odkazujú.
    Delete { category: CategoryId },
}

/// Operácia nad kategóriami: obálka + zámer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryOp {
    pub envelope: OpEnvelope,
    pub kind: CategoryOpKind,
}

impl CategoryOp {
    #[must_use]
    pub fn new(envelope: OpEnvelope, kind: CategoryOpKind) -> Self {
        Self { envelope, kind }
    }
}

/// Zlyhanie pri postupnosti: ktorá operácia v poradí a prečo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyCategoriesError {
    pub index: usize,
    pub source: CategoryError,
}

impl fmt::Display for ApplyCategoriesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "operácia #{} zlyhala: {}",
            self.index + 1,
            self.source
        )
    }
}

/// Strom kategórií jednej knihy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryTree {
    pub id: BookId,
    categories: Vec<Category>,
    last_op: Option<u64>,
}

impl CategoryTree {
    #[must_use]
    pub fn new(id: BookId) -> Self {
        Self {
            id,
            categories: Vec::new(),
            last_op: None,
        }
    }

    #[must_use]
    pub fn categories(&self) -> &[Category] {
        &self.categories
    }

    #[must_use]
    pub fn category(&self, id: CategoryId) -> Option<&Category> {
        self.categories.iter().find(|c| c.id == id)
    }

    #[must_use]
    pub fn category_count(&self) -> usize {
        self.categories.len()
    }

    #[must_use]
    pub fn last_op_id(&self) -> Option<u64> {
        self.last_op
    }

    /// Priami potomkovia, v poradí, v akom boli založení.
    #[must_use]
    pub fn children_of(&self, id: CategoryId) -> Vec<&Category> {
        self.categories
            .iter()
            .filter(|c| c.parent == Some(id))
            .collect()
    }

    /// Všetky id podstromu vrátane `id` samotného. **Bez rekurzie** —
    /// test na prefix materializovanej cesty.
    #[must_use]
    pub fn subtree_ids(&self, id: CategoryId) -> Vec<CategoryId> {
        let Some(node) = self.category(id) else {
            return Vec::new();
        };
        let prefix = node.path.clone();
        self.categories
            .iter()
            .filter(|c| c.path.starts_with(&prefix))
            .map(|c| c.id)
            .collect()
    }

    /// Názvy cesty od korena po `id`. Zoznam, nie pospájaný reťazec —
    /// názov môže obsahovať `:`, a preto sa spájaním strácajú hranice.
    #[must_use]
    pub fn path_names(&self, id: CategoryId) -> Vec<String> {
        let Some(node) = self.category(id) else {
            return Vec::new();
        };
        node.path
            .iter()
            .filter_map(|cid| self.category(*cid).map(|c| c.name.clone()))
            .collect()
    }

    /// Hĺbka celého podstromu pod `id` (sama o sebe = 1 pre list).
    #[must_use]
    pub fn subtree_height(&self, id: CategoryId) -> usize {
        let Some(node) = self.category(id) else {
            return 0;
        };
        let prefix = node.path.clone();
        self.categories
            .iter()
            .filter(|c| c.path.starts_with(&prefix))
            .map(|c| c.path.len() - prefix.len() + 1)
            .max()
            .unwrap_or(0)
    }

    /// Čistá funkcia `(stav, operácia) → stav`.
    pub fn apply(&self, op: &CategoryOp) -> Result<CategoryTree, CategoryError> {
        let mut next = self.clone();
        next.apply_mut(op)?;
        Ok(next)
    }

    /// Postupnosť operácií; pri zlyhaní povie, ktorá položka zlyhala.
    pub fn apply_all(&self, ops: &[CategoryOp]) -> Result<CategoryTree, ApplyCategoriesError> {
        let mut next = self.clone();
        for (index, op) in ops.iter().enumerate() {
            next.apply_mut(op)
                .map_err(|e| ApplyCategoriesError { index, source: e })?;
        }
        Ok(next)
    }

    fn apply_mut(&mut self, op: &CategoryOp) -> Result<(), CategoryError> {
        if op.envelope.book != self.id {
            return Err(CategoryError::BookMismatch {
                expected: self.id,
                got: op.envelope.book,
            });
        }
        if let Some(prev) = self.last_op {
            if op.envelope.op_id <= prev {
                return Err(CategoryError::NonMonotonicOp {
                    previous: prev,
                    got: op.envelope.op_id,
                });
            }
        }

        match &op.kind {
            CategoryOpKind::Create(draft) => self.create(draft)?,
            CategoryOpKind::Rename { category, name } => {
                let idx = self.lookup(*category)?;
                let clean = validate_category_name(name)?;
                let parent = self.categories[idx].parent;
                self.assert_name_free(parent, &clean, *category)?;
                self.categories[idx].name = clean;
            }
            CategoryOpKind::Move {
                category,
                new_parent,
            } => self.move_node(*category, *new_parent)?,
            CategoryOpKind::Delete { category } => self.delete(*category)?,
        }
        self.last_op = Some(op.envelope.op_id);
        Ok(())
    }

    fn create(&mut self, draft: &CategoryDraft) -> Result<(), CategoryError> {
        if self.category(draft.id).is_some() {
            return Err(CategoryError::CategoryIdTaken {
                category: draft.id,
                book: self.id,
            });
        }
        let clean = validate_category_name(&draft.name)?;
        let mut path = Vec::new();
        match draft.parent {
            None => {}
            Some(pid) => {
                let pidx = self.lookup(pid)?;
                if self.categories[pidx].kind != draft.kind {
                    return Err(CategoryError::KindMismatch {
                        category: draft.id,
                        parent: pid,
                        parent_kind: self.categories[pidx].kind,
                        kind: draft.kind,
                    });
                }
                if self.categories[pidx].path.len() >= MAX_DEPTH {
                    return Err(CategoryError::MaxDepthExceeded {
                        depth: self.categories[pidx].path.len() + 1,
                        max: MAX_DEPTH,
                    });
                }
                path = self.categories[pidx].path.clone();
            }
        }
        self.assert_name_free(draft.parent, &clean, draft.id)?;
        path.push(draft.id);
        self.categories.push(Category {
            id: draft.id,
            parent: draft.parent,
            name: clean,
            kind: draft.kind,
            path,
        });
        Ok(())
    }

    fn move_node(
        &mut self,
        category: CategoryId,
        new_parent: Option<CategoryId>,
    ) -> Result<(), CategoryError> {
        let idx = self.lookup(category)?;
        if self.categories[idx].parent == new_parent {
            return Ok(());
        }
        let old_path = self.categories[idx].path.clone();

        // Cyklus: nový rodič nesmie byť vlastný potomok presúvaného uzla.
        // Kontroluje sa **cesta nového rodiča** a či v nej je presúvaný uzol —
        // nie cesta presúvaného uzla. (Opačná verzia, ktorú som napísal
        // prvý, pustila presun koreňa pod jeho vlastného vnuka; test
        // `move_pod_vlastneho_potomka_zamietnuty` to chytá z oboch strán.)
        if let Some(np) = new_parent {
            let pidx = self.lookup(np)?;
            if self.categories[pidx].path.contains(&category) {
                return Err(CategoryError::CycleProhibited {
                    category,
                    new_parent: np,
                });
            }
            if self.categories[pidx].kind != self.categories[idx].kind {
                return Err(CategoryError::KindMismatch {
                    category,
                    parent: np,
                    parent_kind: self.categories[pidx].kind,
                    kind: self.categories[idx].kind,
                });
            }
            // Strop platí pre celý podstrom, nie len pre presúvaný uzol.
            let new_depth = self.categories[pidx].path.len() + 1;
            let height = self.subtree_height(category);
            if new_depth + height - 1 > MAX_DEPTH {
                return Err(CategoryError::MaxDepthExceeded {
                    depth: new_depth + height - 1,
                    max: MAX_DEPTH,
                });
            }
        }

        // Prepis ciest: starý prefix → nový prefix. Platí pre uzol aj potomkov. Platí pre uzol aj potomkov.
        let mut new_prefix = new_parent
            .and_then(|np| self.category(np))
            .map(|p| p.path.clone())
            .unwrap_or_default();
        new_prefix.push(category);
        for c in &mut self.categories {
            if c.path.starts_with(&old_path) {
                let tail = c.path[old_path.len()..].to_vec();
                c.path = new_prefix.clone();
                c.path.extend(tail);
                if c.id == category {
                    c.parent = new_parent;
                }
            }
        }
        Ok(())
    }

    fn delete(&mut self, category: CategoryId) -> Result<(), CategoryError> {
        let idx = self.lookup(category)?;
        let kids: Vec<CategoryId> = self
            .categories
            .iter()
            .filter(|c| c.parent == Some(category))
            .map(|c| c.id)
            .collect();
        if !kids.is_empty() {
            return Err(CategoryError::HasChildren {
                category,
                children: kids.len(),
            });
        }
        self.categories.remove(idx);
        Ok(())
    }

    fn lookup(&self, id: CategoryId) -> Result<usize, CategoryError> {
        self.categories
            .iter()
            .position(|c| c.id == id)
            .ok_or(CategoryError::UnknownCategory {
                category: id,
                book: self.id,
            })
    }

    /// Názov je unikátny **medzi súrodencami** (rovnaký rodič), nie globálne.
    /// Iná rodina môže mať ten istý názov — v účtovníctve je „Doprava“ bežná
    /// v príjmovej aj výdavkovej vetve.
    fn assert_name_free(
        &self,
        parent: Option<CategoryId>,
        clean: &str,
        except: CategoryId,
    ) -> Result<(), CategoryError> {
        let key = name_key(clean);
        if self.categories.iter().any(|c| {
            c.id != except && c.parent == parent && name_key(&c.name) == key
        }) {
            return Err(CategoryError::DuplicateName {
                parent,
                name: clean.to_string(),
            });
        }
        Ok(())
    }
}

/// Názov kategórie: povinný, bez riadiacich znakov, do 200 znakov.
/// Biele znaky sa orežú a vnútorné združia — „Jedlo “ a „Jedlo“ nie sú dve
/// kategórie. Vlastná funkcia namiesto [`crate::account::validate_name`],
/// lebo tá vracia [`crate::AccountError`] a chyby tohto modulu musia zostať
/// vlastné (inak by sa AccountError dostal do verejného rozhrania kategórií).
fn validate_category_name(name: &str) -> Result<String, CategoryError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(CategoryError::EmptyName);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CategoryError::NameControlChars);
    }
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 200 {
        return Err(CategoryError::NameTooLong {
            got: collapsed.chars().count(),
            max: 200,
        });
    }
    Ok(collapsed)
}

/// Pomocná konštrukcia pre testy a volajúceho: operácia s obálkou.
#[must_use]
pub fn cat_op(op_id: u64, at: Date, book: BookId, kind: CategoryOpKind) -> CategoryOp {
    CategoryOp::new(OpEnvelope::new(op_id, at, book), kind)
}
