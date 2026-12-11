//! Étendue de données de 32 octets (conception 5.8).

use crate::codec::{Reader, Writer};
use crate::{EXTENT_SIZE, FormatError, MAX_EXTENT_BLOCKS, Volume};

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
    /// CRC32C des `length × 4096` octets.
    pub checksum: u32,
}

impl Extent {
    /// Décode une étendue (règles propres : longueur, drapeaux, somme).
    pub fn decode(bytes: &[u8; EXTENT_SIZE]) -> Result<Self, FormatError> {
        let mut r = Reader::new(bytes);
        let logical = r.u32()?;
        let length = r.u16()?;
        let flags = r.u16()?;
        let physical = r.u64()?;
        let birth = r.u64()?;
        let checksum = r.checksum()?;
        if length == 0 || length > MAX_EXTENT_BLOCKS || flags != 0 {
            return Err(FormatError::BadExtent);
        }
        Ok(Self {
            logical,
            length,
            physical,
            birth,
            checksum,
        })
    }

    /// Encode l'étendue.
    #[must_use]
    pub fn encode(&self) -> [u8; EXTENT_SIZE] {
        let mut b = [0u8; EXTENT_SIZE];
        let mut w = Writer::new(&mut b);
        // 4 + 2 + 2 + 8 + 8 + 8 = 32 octets : ne peut pas échouer.
        let _ = w
            .u32(self.logical)
            .and_then(|()| w.u16(self.length))
            .and_then(|()| w.u16(0))
            .and_then(|()| w.u64(self.physical))
            .and_then(|()| w.u64(self.birth))
            .and_then(|()| w.checksum(self.checksum));
        b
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
