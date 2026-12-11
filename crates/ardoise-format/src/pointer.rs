//! Pointeur de 32 octets (conception 5.5).

use crate::codec::{Reader, Writer};
use crate::{BlockKind, FormatError, POINTER_SIZE, Volume};

/// Pointeur non nul vers un bloc : adresse, naissance, somme, genre, niveau.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pointer {
    /// Numéro du bloc désigné.
    pub block: u64,
    /// Génération de naissance du bloc.
    pub birth: u64,
    /// CRC32C des 4 096 octets du bloc.
    pub checksum: u32,
    /// Genre du bloc désigné.
    pub kind: BlockKind,
    /// Niveau du bloc désigné (0 pour une feuille).
    pub level: u8,
}

impl Pointer {
    /// Décode un pointeur ; `None` pour le pointeur nul (32 octets nuls).
    ///
    /// Règles vérifiées ici : réservés nuls, bits hauts de la somme nuls,
    /// genre désignable, bloc non nul. Les règles qui dépendent du volume
    /// sont dans [`Pointer::check`].
    pub fn decode(bytes: &[u8; POINTER_SIZE]) -> Result<Option<Self>, FormatError> {
        if bytes.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let mut r = Reader::new(bytes);
        let block = r.u64()?;
        let birth = r.u64()?;
        let checksum = r.checksum()?;
        let kind = r.u8()?;
        let level = r.u8()?;
        r.zeros(6)?;
        if block == 0 {
            return Err(FormatError::BadPointer);
        }
        let kind = BlockKind::from_pointer_byte(kind)?;
        Ok(Some(Self {
            block,
            birth,
            checksum,
            kind,
            level,
        }))
    }

    /// Encode un pointeur (`None` : pointeur nul).
    #[must_use]
    pub fn encode(p: Option<&Self>) -> [u8; POINTER_SIZE] {
        let mut b = [0u8; POINTER_SIZE];
        if let Some(p) = p {
            let mut w = Writer::new(&mut b);
            // 8 + 8 + 8 + 1 + 1 = 26 octets dans un tampon de 32 : ces
            // écritures ne peuvent pas échouer.
            let _ = w
                .u64(p.block)
                .and_then(|()| w.u64(p.birth))
                .and_then(|()| w.checksum(p.checksum))
                .and_then(|()| w.u8(p.kind as u8))
                .and_then(|()| w.u8(p.level));
        }
        b
    }

    /// Vérifie le pointeur dans un volume : bloc dans le volume et hors des
    /// superblocs, naissance dans `1..=génération`, genre et niveau attendus.
    pub fn check(&self, vol: &Volume, kind: BlockKind, level: u8) -> Result<(), FormatError> {
        if self.block >= vol.total_blocks || vol.is_superblock(self.block) {
            return Err(FormatError::PointerOutOfVolume);
        }
        vol.check_birth(self.birth)?;
        if self.kind != kind {
            return Err(FormatError::BadKind);
        }
        if self.level != level {
            return Err(FormatError::BadLevel);
        }
        Ok(())
    }
}
