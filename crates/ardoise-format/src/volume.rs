//! Géométrie d'un volume monté : ce dont la validation a besoin.

use crate::FormatError;

/// Taille du volume et génération montée.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    /// Nombre de blocs du volume.
    pub total_blocks: u64,
    /// Génération montée : aucune naissance ne peut la dépasser.
    pub generation: u64,
}

impl Volume {
    /// Vrai si `block` est l'un des quatre superblocs.
    #[must_use]
    pub fn is_superblock(&self, block: u64) -> bool {
        block < 2 || block >= self.total_blocks.saturating_sub(2)
    }

    /// Vérifie que `[start, start + len)` est dans le volume, hors des
    /// superblocs.
    pub fn check_range(&self, start: u64, len: u64) -> Result<(), FormatError> {
        let end = start
            .checked_add(len)
            .ok_or(FormatError::ExtentOutOfVolume)?;
        if start < 2 || end > self.total_blocks.saturating_sub(2) {
            return Err(FormatError::ExtentOutOfVolume);
        }
        Ok(())
    }

    /// Vérifie une génération de naissance : `1 ≤ naissance ≤ génération`.
    pub fn check_birth(&self, birth: u64) -> Result<(), FormatError> {
        if birth == 0 || birth > self.generation {
            Err(FormatError::BadBirth)
        } else {
            Ok(())
        }
    }
}
