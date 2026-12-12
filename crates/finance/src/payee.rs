//! Príjemcovia (MYHSN-80 / F18e) — rez 2a: entita + **vzory ako hľadané
//! operácie** + keyset stránkovanie.
//!
//! ## Prečo je vzor operácia a nie entita
//! Karta WI 56 to ukladá doslovne: „vzory príjemcov sú hľadané operácie, nie
//! samostatná entita — stránkovanie keyset“. To nie je štýl, je to dôsledok:
//! keby bol vzor uložený, dostaneme druhú, tichú vrstvu pravdy — používateľ
//! vidí výsledok hľadania, ale pri zavretí aplikácie sa stratí, zatiaľ čo
//! uložený vzor pretrváva a mení sa bez vedomia používateľa. Preto
//! [`PayeeBook::find`] je **čítanie**: žiadna operácia, žiadny zápis, žiadny
//! stav navyše. Test `vzor_neni_entita_a_nemeni_stav` to uzamyká.
//!
//! ## Prečo keyset a nie OFFSET
//! `OFFSET 50` pri raste zoznamu buď duplicuje, alebo preskakuje záznamy —
//! výsledok druhej strany závisí od toho, čo sa vložilo medzi dve strany.
//! Kľúčové stránkovanie posúva kurzor po **usporiadanom kľúči**
//! `(name_key, id)`, takže každá strana nadväzuje na posledný vrátený záznam.
//! Dôsledok, ktorý treba vedome prijať: záznam vložený *pod* už posunutý
//! kurzor sa v nasledujúcich stranách neobjaví. To je správne — stránka
//! nesľubuje konzistentný snapshot celého zoznamu, sľubuje, že sa nikde
//! neopakuje a nepreskakuje. Testy `keyset_bez_duplikatov_a_bez_medzier` a
//! `keyset_neprekvapí_vlozenim_medzi_stranami` to držia.
//!
//! ## Vzory: vlastné, bez novej závislosti
//! Sintax je `*` (ľubovoľný reťazec), `?` (jeden znak), `\` escape. Žiadny
//! regex crate, žiadny glob crate — `crates/finance` má v grafe len
//! `rust_decimal` a pridanie závislosti by zmenilo licenčný graf, ktorý
//! kontroluje `tools/notices.py --check`. Match je iteratívny so backtrackingom
//! na `*`, lineárny na pamäť.
//!
//! Zámerne sa matchuje na **normalizovanom kľúči** ([`crate::account::name_key`]),
//! teda case-insensitive so združenými biele znakmi. Dôsledok: `?` počíta
//! združenú medzeru ako jeden znak — `a?b` parí „a b“ aj „a  b“, ale neparí
//! „axxb“. Test `vzor_pari_na_normalizovanom_kluci`.
//!
//! ## Čo tento rez zámerne nerieši
//! **Zlučovanie príjemcov** (aliasy) je rez 2b — pridáva vlastnú triedu chýb
//! (cyklus v reťazci aliasov) a nechcem ju miešať do hľadania. **Referenčná
//! integrita na transakcie** patrí F18c: doména tu transakcie nevidí, takže
//! zmazanie príjemca je povolené; F18a/F18c musia zamietnuť zmazanie
//! príjemca, na ktorý ukazuje položka, inak zostane visieť. Toto je
//! obmedzenie, nie zabudnutie — je to napísané aj pri [`PayeeOpKind::Delete`].
//!
//! Kód Money Manager Ex sme nečítali. Funkcia je prevzatá z manuálu a zo
//! zadania F18e (karta WI 56), štruktúra domény z doc 1018 a D-35.

use core::fmt;

use crate::account::{name_key, MAX_NAME_CHARS};
use crate::book::OpEnvelope;
use crate::error::PayeeError;
use crate::ids::{BookId, PayeeId};
use crate::rate::Date;

/// Dĺžka hľadaného vzoru. Príjemcovia majú názov do 200 znakov, vzor je
/// kratší, lebo sa matchuje cez celú kolekciu.
pub const MAX_PATTERN_CHARS: usize = 100;

/// Horná hranica veľkosti strany. Dolná hranica je 1; nula nie je strana.
pub const MAX_PAGE_SIZE: usize = 100;

/// Jedna príjemca. `archived` je filter, nie zmazanie — archivovaný príjemca
/// sa v hľadaní neobjaví, pokiaľ si ho pýtame explicitne, ale transakcie na
/// neho stále ukazujú.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payee {
    pub id: PayeeId,
    pub name: String,
    pub archived: bool,
}

/// Nový príjemca. ID prináša operácia (D-35), doména nič negeneruje.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayeeDraft {
    pub id: PayeeId,
    pub name: String,
}

/// Zmena nad príjemcami.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayeeOpKind {
    Create(PayeeDraft),
    Rename { payee: PayeeId, name: String },
    /// Archivácia je idempotentná: druhá archivácia nie je chyba, je to
    /// operácia bez zmeny. `op_id` sa spotrebuje tak či tak, inak by sa
    /// nedala odlíšiť od nového zápisu.
    Archive { payee: PayeeId },
    Unarchive { payee: PayeeId },
    /// Doména tu nevidí transakcie, preto zmazanie nedokáže overiť, či na
    /// príjemcu niečo visí. **F18a/F18c to musia overiť v perzistencii** —
    /// inak zostanu položky ukazovať na vymazaného príjemcu bez hlásenia.
    Delete { payee: PayeeId },
}

/// Operácia nad príjemcami: obálka (ID, čas, kniha) + čo sa mení.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayeeOp {
    pub envelope: OpEnvelope,
    pub kind: PayeeOpKind,
}

impl PayeeOp {
    pub fn new(op_id: u64, at: Date, book: BookId, kind: PayeeOpKind) -> Self {
        Self {
            envelope: OpEnvelope::new(op_id, at, book),
            kind,
        }
    }
}

/// Skrátene: operácia nad príjemcami.
pub fn payee_op(op_id: u64, at: Date, book: BookId, kind: PayeeOpKind) -> PayeeOp {
    PayeeOp::new(op_id, at, book, kind)
}

/// Zlyhanie postupnosti: v poradí operácií padla operácia na indexe `index`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyPayeesError {
    pub index: usize,
    pub source: PayeeError,
}

impl fmt::Display for ApplyPayeesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "operácia {} zlyhala: {}", self.index, self.source)
    }
}

impl std::error::Error for ApplyPayeesError {}

// =============================================================================
// Vzor (pattern) — hľadaná operácia, nie entita
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnyChar,
    AnySeq,
}

/// Kompilovaný hľadaný vzor. Vznikne na chvíľu volania `find`, nikde sa
/// neuchováva — presne to je zmysel požiadavky „vzory sú operácie, nie entita“.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    tokens: Vec<Token>,
    /// true, ak vzor nič nehľadá (prázdny reťazec) — vracia všetky.
    empty: bool,
}

impl Pattern {
    /// Sintax: `*` ľubovoľný reťazec, `?` jeden znak, `\` escape pred
    /// `*`, `?`, `\`. Zvyšok je literál.
    pub fn parse(src: &str) -> Result<Self, PayeeError> {
        // Vzor sa normalizuje **rovnako ako názvy** (orezať, združiť biele,
        // lowercase). Inak by literál s veľkým písmenom („Internet“)
        // nenaparuje nikdy nič, lebo názvy sa matchujú cez normalizovaný
        // kľúč. Chybu chytil test `vzor_hviezdka_a_pytajnik_paria_co_maju`.
        // Dôsledok: pozícia v chybovom hlásení je pozícia v normalizovanom
        // vzore, nie v tom, čo napísal používateľ.
        let normalized = name_key(src);
        let chars: Vec<char> = normalized.chars().collect();
        if chars.len() > MAX_PATTERN_CHARS {
            return Err(PayeeError::PatternTooLong {
                got: chars.len(),
                max: MAX_PATTERN_CHARS,
            });
        }
        let mut tokens = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '*' => tokens.push(Token::AnySeq),
                '?' => tokens.push(Token::AnyChar),
                '\\' => {
                    let next = chars.get(i + 1).copied();
                    match next {
                        Some(c) => {
                            tokens.push(Token::Literal(c));
                            i += 1;
                        }
                        None => {
                            return Err(PayeeError::PatternDanglingEscape { at: i });
                        }
                    }
                }
                c => tokens.push(Token::Literal(c)),
            }
            i += 1;
        }
        Ok(Self {
            tokens,
            empty: chars.is_empty(),
        })
    }

    pub fn matches_name(&self, name: &str) -> bool {
        self.matches_key(&name_key(name))
    }

    /// Match na normalizovanom kľúči. Iteratívny algoritmus so záložkou na
    /// poslednú `*` — bez rekurzie a bez exponenciálneho bludiska.
    fn matches_key(&self, key: &str) -> bool {
        let text: Vec<char> = key.chars().collect();
        let mut ti = 0usize; // text
        let mut pi = 0usize; // tokens
        let mut star: Option<usize> = None;
        let mut star_ti = 0usize;
        while ti < text.len() {
            match self.tokens.get(pi) {
                Some(Token::AnyChar) => {
                    ti += 1;
                    pi += 1;
                }
                Some(Token::Literal(c)) if *c == text[ti] => {
                    ti += 1;
                    pi += 1;
                }
                Some(Token::AnySeq) => {
                    star = Some(pi);
                    star_ti = ti;
                    pi += 1;
                }
                _ => {
                    // Nenzhoda: vráť sa na poslednú `*` a natiahni ju o znak.
                    match star {
                        Some(sp) => {
                            star_ti += 1;
                            ti = star_ti;
                            pi = sp + 1;
                        }
                        None => return false,
                    }
                }
            }
        }
        // Zvyšok vzoru musia tvoriť len `*`, inak text neskončil.
        self.tokens[pi..].iter().all(|t| *t == Token::AnySeq)
    }
}

/// Kurzor pre keyset stránkovanie: posledný vrátený záznam podľa
/// usporiadaného kľúča `(name_key, id)`. Pole sú súkromné zámerne — kurzor
/// sa nepoužíva na nič iné ako vrátenie ďalšej strany.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    name_key: String,
    after: PayeeId,
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.name_key, self.after)
    }
}

/// Jedna strana výsledku. `next` je `None`, keď už nie sú ďalšie záznamy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayeePage {
    pub items: Vec<Payee>,
    pub next: Option<Cursor>,
}

// =============================================================================
// Kniha príjemcov
// =============================================================================

/// Projekcia príjemcov pre jednu knihu. `apply` je čistá funkcia
/// (stav, operácia) → stav, dva nezávislé prechody tou istou postupnosťou
/// dajú identický výsledok (D-35).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayeeBook {
    id: BookId,
    payees: Vec<Payee>,
    last_op: Option<u64>,
}

impl PayeeBook {
    pub fn new(book: BookId) -> Self {
        Self {
            id: book,
            payees: Vec::new(),
            last_op: None,
        }
    }

    pub fn book(&self) -> BookId {
        self.id
    }

    pub fn payees(&self) -> &[Payee] {
        &self.payees
    }

    pub fn payee(&self, payee: PayeeId) -> Option<&Payee> {
        self.payees.iter().find(|p| p.id == payee)
    }

    pub fn payee_count(&self) -> usize {
        self.payees.len()
    }

    pub fn last_op_id(&self) -> Option<u64> {
        self.last_op
    }

    /// Náhľad: aplikuje operáciu a vráti nový stav.
    pub fn apply(&self, op: &PayeeOp) -> Result<Self, PayeeError> {
        let mut next = self.clone();
        next.apply_mut(op)?;
        Ok(next)
    }

    pub fn apply_all(&self, ops: &[PayeeOp]) -> Result<Self, ApplyPayeesError> {
        let mut acc = self.clone();
        for (index, op) in ops.iter().enumerate() {
            acc.apply_mut(op).map_err(|source| ApplyPayeesError { index, source })?;
        }
        Ok(acc)
    }

    fn apply_mut(&mut self, op: &PayeeOp) -> Result<(), PayeeError> {
        if op.envelope.book != self.id {
            return Err(PayeeError::BookMismatch {
                expected: self.id,
                got: op.envelope.book,
            });
        }
        if let Some(prev) = self.last_op {
            if op.envelope.op_id <= prev {
                return Err(PayeeError::NonMonotonicOp {
                    previous: prev,
                    got: op.envelope.op_id,
                });
            }
        }
        match &op.kind {
            PayeeOpKind::Create(draft) => self.create(draft)?,
            PayeeOpKind::Rename { payee, name } => self.rename(*payee, name)?,
            PayeeOpKind::Archive { payee } => self.set_archived(*payee, true)?,
            PayeeOpKind::Unarchive { payee } => self.set_archived(*payee, false)?,
            PayeeOpKind::Delete { payee } => self.delete(*payee)?,
        }
        self.last_op = Some(op.envelope.op_id);
        Ok(())
    }

    fn create(&mut self, draft: &PayeeDraft) -> Result<(), PayeeError> {
        if self.payee(draft.id).is_some() {
            return Err(PayeeError::PayeeIdTaken {
                payee: draft.id,
                book: self.id,
            });
        }
        let name = validate_payee_name(&draft.name)?;
        self.assert_name_free(&name, None)?;
        self.payees.push(Payee {
            id: draft.id,
            name,
            archived: false,
        });
        Ok(())
    }

    fn rename(&mut self, payee: PayeeId, raw: &str) -> Result<(), PayeeError> {
        let name = validate_payee_name(raw)?;
        self.assert_name_free(&name, Some(payee))?;
        let idx = self.lookup(payee)?;
        self.payees[idx].name = name;
        Ok(())
    }

    fn set_archived(&mut self, payee: PayeeId, archived: bool) -> Result<(), PayeeError> {
        let idx = self.lookup(payee)?;
        self.payees[idx].archived = archived;
        Ok(())
    }

    fn delete(&mut self, payee: PayeeId) -> Result<(), PayeeError> {
        let idx = self.lookup(payee)?;
        self.payees.remove(idx);
        Ok(())
    }

    fn lookup(&self, payee: PayeeId) -> Result<usize, PayeeError> {
        self.payees
            .iter()
            .position(|p| p.id == payee)
            .ok_or(PayeeError::UnknownPayee {
                payee,
                book: self.id,
            })
    }

    /// Názov je unikátny v celej knihe (nie globálne): MMEX zlučuje rovnakých
    /// príjemcov, takže duplicity by boli tichá entropia.
    fn assert_name_free(&self, name: &str, except: Option<PayeeId>) -> Result<(), PayeeError> {
        let key = name_key(name);
        if self
            .payees
            .iter()
            .any(|p| Some(p.id) != except && name_key(&p.name) == key)
        {
            return Err(PayeeError::DuplicateName { name: key });
        }
        Ok(())
    }

    /// **Hľadanie, nie zápis.** Vzor sa parsovaním nezachováva, kniha sa
    /// nemení. Archív sa zapája len na explicitné želanie.
    pub fn find(
        &self,
        pattern: &str,
        after: Option<&Cursor>,
        limit: usize,
        include_archived: bool,
    ) -> Result<PayeePage, PayeeError> {
        if limit == 0 {
            return Err(PayeeError::LimitZero);
        }
        if limit > MAX_PAGE_SIZE {
            return Err(PayeeError::LimitTooLarge {
                got: limit,
                max: MAX_PAGE_SIZE,
            });
        }
        let pat = Pattern::parse(pattern)?;
        let mut hits: Vec<&Payee> = self
            .payees
            .iter()
            .filter(|p| include_archived || !p.archived)
            .filter(|p| pat.empty || pat.matches_name(&p.name))
            .collect();
        // Usporiadanie podľa kľúča, nie podľa poradia vektora — inak by
        // stránkovanie záviselo od histórie vkládania.
        hits.sort_by(|a, b| {
            name_key(&a.name)
                .cmp(&name_key(&b.name))
                .then(a.id.cmp(&b.id))
        });
        if let Some(c) = after {
            hits.retain(|p| (name_key(&p.name), p.id) > (c.name_key.clone(), c.after));
        }
        let take = limit.min(hits.len());
        let items: Vec<Payee> = hits.iter().take(take).map(|p| (*p).clone()).collect();
        let next = if items.len() == take && take < hits.len() {
            items.last().map(|last| Cursor {
                name_key: name_key(&last.name),
                after: last.id,
            })
        } else {
            None
        };
        Ok(PayeePage { items, next })
    }
}

/// Názov príjemca: povinný, bez riadiacich znakov, do [`MAX_NAME_CHARS`].
/// Vlastná kópia, lebo `account::validate_name` vracia `AccountError`.
fn validate_payee_name(name: &str) -> Result<String, PayeeError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(PayeeError::EmptyName);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(PayeeError::NameControlChars);
    }
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = collapsed.chars().count();
    if count > MAX_NAME_CHARS {
        return Err(PayeeError::NameTooLong {
            got: count,
            max: MAX_NAME_CHARS,
        });
    }
    Ok(collapsed)
}
