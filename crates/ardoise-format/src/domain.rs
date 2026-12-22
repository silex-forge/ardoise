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

/// Algorithme de chiffrement 0 : aucun.
pub const CIPHER_NONE: u8 = 0;
/// Algorithme de chiffrement 1 (0.19.0) : XChaCha20-Poly1305 par étendue,
/// nonce aléatoire rangé, clé dérivée par HKDF-SHA-512 (Onyx).
pub const CIPHER_XCHACHA20_POLY1305: u8 = 1;
/// Fin des champs définis de l'enregistrement (le reste est réservé).
const DEFINED: usize = 56;

/// Domaine de quota : limite et usage en blocs, limite et nombre d'objets
/// (0.18.0), identité.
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
    /// Limite en objets, fichiers et dossiers (`u64::MAX` : sans limite ;
    /// 0 dans le domaine système, qui ne les compte pas).
    pub objects_limit: u64,
    /// Algorithme de chiffrement de ses fichiers ([`CIPHER_NONE`] ou
    /// [`CIPHER_XCHACHA20_POLY1305`], jamais pour le système).
    pub cipher: u8,
    /// Version de la clé maîtresse dont sa clé est dérivée (0 sans
    /// chiffrement) ; change à chaque rotation.
    pub key_version: u32,
    /// Objets comptés : fichiers et dossiers du domaine (jamais ceux du
    /// domaine système). Juste seulement sur un volume qui porte
    /// [`crate::RO_COMPAT_OBJECT_COUNTS`].
    pub objects: u64,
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
        // Chiffrement : algorithme (33) et version de clé (36..40), nulle
        // sans chiffrement.
        let cipher = r.u8()?;
        r.zeros(2)?;
        let key_version = r.u32()?;
        match cipher {
            CIPHER_NONE if key_version == 0 => {}
            CIPHER_XCHACHA20_POLY1305 => {}
            _ => return Err(FormatError::UnknownCipher),
        }
        let objects_limit = r.u64()?;
        let objects = r.u64()?;
        r.zeros(DOMAIN_SIZE - DEFINED)?;
        if usage > limit || objects > objects_limit {
            return Err(FormatError::DomainOverLimit);
        }
        Ok(Self {
            limit,
            usage,
            user,
            application,
            kind,
            objects_limit,
            objects,
            cipher,
            key_version,
        })
    }

    /// Le domaine chiffre ses fichiers.
    #[must_use]
    pub const fn encrypted(&self) -> bool {
        self.cipher != CIPHER_NONE
    }

    /// Encode l'enregistrement.
    #[must_use]
    pub fn encode(&self) -> [u8; DOMAIN_SIZE] {
        let mut b = [0u8; DOMAIN_SIZE];
        let mut w = Writer::new(&mut b);
        // 56 octets dans 128 : ne peut pas échouer.
        let _ = w
            .u64(self.limit)
            .and_then(|()| w.u64(self.usage))
            .and_then(|()| w.u64(self.user))
            .and_then(|()| w.u64(self.application))
            .and_then(|()| w.u8(self.kind as u8))
            .and_then(|()| w.u8(self.cipher))
            .and_then(|()| w.u16(0))
            .and_then(|()| w.u32(self.key_version))
            .and_then(|()| w.u64(self.objects_limit))
            .and_then(|()| w.u64(self.objects));
        b
    }
}

/// Règles de la table entière (5.11) : de 1 à [`MAX_DOMAINS`] domaines ; le
/// domaine 0 est le système (genre système, utilisateur et application 0,
/// sans limite de blocs, objets ni limités ni comptés) ; aucun autre n'est
/// de genre système.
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
        system
            && d.user == 0
            && d.application == 0
            && d.limit == u64::MAX
            && d.objects_limit == 0
            && d.objects == 0
            && d.cipher == CIPHER_NONE
    } else {
        !system
    };
    if ok {
        Ok(())
    } else {
        Err(FormatError::BadSystemDomain)
    }
}
