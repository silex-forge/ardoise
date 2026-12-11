//! Enregistrement de domaine de quota, 128 octets (conception 5.11).
//!
//! Un domaine est le couple (utilisateur, application) que `permd` attribue ;
//! il porte le quota et, plus tard, l'algorithme et l'emplacement de la clé
//! du chiffrement authentifié de ce couple. La clé elle-même n'est jamais
//! écrite : `accountd` la dérive de la clé maîtresse de l'utilisateur, du
//! UUID du volume et du numéro de domaine, et l'installe dans `fs`. Les
//! champs sont réservés dès la v2 (nuls) : activer le chiffrement ne
//! changera pas la disposition de la table.

use crate::codec::{Reader, Writer};
use crate::{DOMAIN_SIZE, DomainKind, FormatError, MAX_DOMAINS};

/// Algorithme de chiffrement 0 : aucun (seul connu en v2).
pub const CIPHER_NONE: u8 = 0;
/// Fin des champs définis de l'enregistrement (le reste est réservé).
const DEFINED: usize = 40;

/// Domaine de quota : limite et usage en blocs, identité.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Domain {
    /// Limite en blocs (`u64::MAX` : sans limite).
    pub limit: u64,
    /// Blocs comptés.
    pub usage: u64,
    /// Utilisateur, attribué par `permd` (0 pour le système).
    pub user: u64,
    /// Application, attribuée par `permd` (0 pour le système et pour les
    /// fichiers propres de l'utilisateur).
    pub application: u64,
    /// Genre.
    pub kind: DomainKind,
}

impl Domain {
    /// Décode un enregistrement.
    pub fn decode(bytes: &[u8; DOMAIN_SIZE]) -> Result<Self, FormatError> {
        let mut r = Reader::new(bytes);
        let limit = r.u64()?;
        let usage = r.u64()?;
        let user = r.u64()?;
        let application = r.u64()?;
        let kind = DomainKind::from_byte(r.u8()?)?;
        // Chiffrement : algorithme (33) et emplacement de clé (36..40). Seul
        // « aucun » est connu en v2, et l'emplacement est alors nul.
        if r.u8()? != CIPHER_NONE {
            return Err(FormatError::UnknownCipher);
        }
        r.zeros(2)?;
        if r.u32()? != 0 {
            return Err(FormatError::UnknownCipher);
        }
        r.zeros(DOMAIN_SIZE - DEFINED)?;
        if usage > limit {
            return Err(FormatError::DomainOverLimit);
        }
        Ok(Self {
            limit,
            usage,
            user,
            application,
            kind,
        })
    }

    /// Encode l'enregistrement (sans chiffrement).
    #[must_use]
    pub fn encode(&self) -> [u8; DOMAIN_SIZE] {
        let mut b = [0u8; DOMAIN_SIZE];
        let mut w = Writer::new(&mut b);
        // 4 × 8 + 1 octets dans 128 : ne peut pas échouer.
        let _ = w
            .u64(self.limit)
            .and_then(|()| w.u64(self.usage))
            .and_then(|()| w.u64(self.user))
            .and_then(|()| w.u64(self.application))
            .and_then(|()| w.u8(self.kind as u8));
        b
    }
}

/// Règles de la table entière (5.11) : de 1 à [`MAX_DOMAINS`] domaines ; le
/// domaine 0 est le système (genre système, utilisateur et application 0,
/// sans limite) ; aucun autre n'est de genre système.
pub fn validate_domains(list: &[Domain]) -> Result<(), FormatError> {
    if list.is_empty() || list.len() as u64 > MAX_DOMAINS {
        return Err(FormatError::BadSize);
    }
    for (i, d) in list.iter().enumerate() {
        check_domain(i, d)?;
    }
    Ok(())
}

/// Règle propre au domaine d'indice `index` (voir [`validate_domains`]).
pub fn check_domain(index: usize, d: &Domain) -> Result<(), FormatError> {
    let system = d.kind == DomainKind::System;
    let ok = if index == 0 {
        system && d.user == 0 && d.application == 0 && d.limit == u64::MAX
    } else {
        !system
    };
    if ok {
        Ok(())
    } else {
        Err(FormatError::BadSystemDomain)
    }
}
