//! Enregistrement de domaine de quota, 32 octets (conception 5.11).

use crate::codec::{Reader, Writer};
use crate::{DOMAIN_SIZE, DomainKind, FormatError, MAX_DOMAINS};

/// Domaine de quota : limite et usage en blocs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Domain {
    /// Limite en blocs (`u64::MAX` : sans limite).
    pub limit: u64,
    /// Blocs comptés.
    pub usage: u64,
    /// Identité attribuée par `permd` (0 pour le système).
    pub identity: u64,
    /// Genre.
    pub kind: DomainKind,
    /// Clé de chiffrement future (0 en v1).
    pub key: u32,
}

impl Domain {
    /// Décode un enregistrement.
    pub fn decode(bytes: &[u8; DOMAIN_SIZE]) -> Result<Self, FormatError> {
        let mut r = Reader::new(bytes);
        let limit = r.u64()?;
        let usage = r.u64()?;
        let identity = r.u64()?;
        let kind = DomainKind::from_byte(r.u8()?)?;
        r.zeros(3)?;
        let key = r.u32()?;
        if key != 0 {
            return Err(FormatError::NonZeroReserved);
        }
        if usage > limit {
            return Err(FormatError::DomainOverLimit);
        }
        Ok(Self {
            limit,
            usage,
            identity,
            kind,
            key,
        })
    }

    /// Encode l'enregistrement.
    #[must_use]
    pub fn encode(&self) -> [u8; DOMAIN_SIZE] {
        let mut b = [0u8; DOMAIN_SIZE];
        let mut w = Writer::new(&mut b);
        // 8 + 8 + 8 + 1 + 3 + 4 = 32 octets : ne peut pas échouer.
        let _ = w
            .u64(self.limit)
            .and_then(|()| w.u64(self.usage))
            .and_then(|()| w.u64(self.identity))
            .and_then(|()| w.u8(self.kind as u8))
            .and_then(|()| w.skip(3))
            .and_then(|()| w.u32(self.key));
        b
    }
}

/// Règles de la table entière (5.11) : de 1 à [`MAX_DOMAINS`] domaines ; le
/// domaine 0 est le système (genre système, identité 0, sans limite) ;
/// aucun autre n'est de genre système.
pub fn validate_domains(list: &[Domain]) -> Result<(), FormatError> {
    if list.is_empty() || list.len() as u64 > MAX_DOMAINS {
        return Err(FormatError::BadSize);
    }
    for (i, d) in list.iter().enumerate() {
        let system = d.kind == DomainKind::System;
        let ok = if i == 0 {
            system && d.identity == 0 && d.limit == u64::MAX
        } else {
            !system
        };
        if !ok {
            return Err(FormatError::BadSystemDomain);
        }
    }
    Ok(())
}
