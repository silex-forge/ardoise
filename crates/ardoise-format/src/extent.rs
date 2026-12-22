//! Étendue de données de 32 octets (conception 5.8), et étendue scellée de
//! 72 octets d'un objet chiffré (5.13, 0.19.0).

use crate::codec::{Reader, Writer};
use crate::{
    EXTENT_SIZE, FormatError, MAX_EXTENT_BLOCKS, SEAL_NONCE_LEN, SEAL_TAG_LEN, SEALED_EXTENT_SIZE,
    Volume,
};

/// Drapeau 0 d'une étendue : scellée (nonce et étiquette la suivent).
const SEALED: u16 = 1;

/// Nonce et étiquette d'un contenu scellé par XChaCha20-Poly1305 : le
/// nonce est tiré de l'aléa à chaque écriture et rangé, jamais dérivé.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Seal {
    /// Nonce de 24 octets.
    pub nonce: [u8; SEAL_NONCE_LEN],
    /// Étiquette d'authentification.
    pub tag: [u8; SEAL_TAG_LEN],
}

/// Suite de blocs contigus d'un fichier, avec sa somme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Extent {
    /// Premier bloc du fichier couvert.
    pub logical: u32,
    /// Nombre de blocs, de 1 à 16.
    pub length: u16,
    /// Premier bloc physique.
    pub physical: u64,
    /// Génération de naissance.
    pub birth: u64,
    /// CRC32C des `length × 4096` octets **écrits** (le chiffré, pour une
    /// étendue scellée : la somme se vérifie sans clé).
    pub checksum: u32,
    /// Nonce et étiquette, si l'étendue est scellée (objet chiffré).
    pub seal: Option<Seal>,
}

impl Extent {
    /// Décode une étendue de 32 octets, non scellée (règles propres :
    /// longueur, drapeaux, somme).
    pub fn decode(bytes: &[u8; EXTENT_SIZE]) -> Result<Self, FormatError> {
        // Sur 32 octets, aucun drapeau : une étendue scellée en fait 72.
        if bytes.get(6..8) != Some(&[0, 0]) {
            return Err(FormatError::BadExtent);
        }
        Self::read(&mut Reader::new(bytes))
    }

    /// Lit une étendue, scellée (72 octets) ou non (32), selon son
    /// drapeau.
    pub fn read(r: &mut Reader<'_>) -> Result<Self, FormatError> {
        let logical = r.u32()?;
        let length = r.u16()?;
        let flags = r.u16()?;
        let physical = r.u64()?;
        let birth = r.u64()?;
        let checksum = r.checksum()?;
        if length == 0 || length > MAX_EXTENT_BLOCKS {
            return Err(FormatError::BadExtent);
        }
        let seal = match flags {
            0 => None,
            SEALED => Some(Seal {
                nonce: r.array()?,
                tag: r.array()?,
            }),
            _ => return Err(FormatError::BadExtent),
        };
        Ok(Self {
            logical,
            length,
            physical,
            birth,
            checksum,
            seal,
        })
    }

    /// Écrit l'étendue : 32 octets, ou 72 si elle est scellée.
    pub fn write(&self, w: &mut Writer<'_>) -> Result<(), FormatError> {
        w.u32(self.logical)?;
        w.u16(self.length)?;
        w.u16(if self.seal.is_some() { SEALED } else { 0 })?;
        w.u64(self.physical)?;
        w.u64(self.birth)?;
        w.checksum(self.checksum)?;
        if let Some(s) = &self.seal {
            w.put(&s.nonce)?;
            w.put(&s.tag)?;
        }
        Ok(())
    }

    /// Encode une étendue non scellée (32 octets).
    ///
    /// # Errors
    /// [`FormatError::BadFlags`] si l'étendue est scellée : ses 72 octets
    /// s'écrivent par [`Extent::write`].
    pub fn encode(&self) -> Result<[u8; EXTENT_SIZE], FormatError> {
        if self.seal.is_some() {
            return Err(FormatError::BadFlags);
        }
        let mut b = [0u8; EXTENT_SIZE];
        self.write(&mut Writer::new(&mut b))?;
        Ok(b)
    }

    /// Place de l'étendue dans un nœud.
    #[must_use]
    pub const fn size(&self) -> usize {
        if self.seal.is_some() {
            SEALED_EXTENT_SIZE
        } else {
            EXTENT_SIZE
        }
    }

    /// Premier bloc logique après l'étendue.
    #[must_use]
    pub fn logical_end(&self) -> u64 {
        u64::from(self.logical).saturating_add(u64::from(self.length))
    }

    /// Vérifie l'étendue dans un volume : blocs dans le volume, hors des
    /// superblocs ; naissance dans `1..=génération`.
    pub fn check(&self, vol: &Volume) -> Result<(), FormatError> {
        vol.check_range(self.physical, u64::from(self.length))?;
        vol.check_birth(self.birth)
    }
}

/// Toutes les étendues d'une suite sont scellées, ou aucune ; rend
/// laquelle des deux (une suite vide n'est pas scellée).
pub fn sealed_list(list: &[Extent]) -> Result<bool, FormatError> {
    let sealed = list.first().is_some_and(|e| e.seal.is_some());
    if list.iter().any(|e| e.seal.is_some() != sealed) {
        return Err(FormatError::BadFlags);
    }
    Ok(sealed)
}
