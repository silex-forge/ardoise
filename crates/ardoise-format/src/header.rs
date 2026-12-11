//! En-tête de 32 octets des nœuds (genres 3, 4, 5 ; conception 5.6).

use crate::codec::{Reader, Writer};
use crate::{Block, BlockKind, FormatError, Pointer};

/// En-tête d'un nœud d'objet ou d'arbre B+.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeHeader {
    /// Genre du bloc.
    pub kind: BlockKind,
    /// Niveau (0 : feuille).
    pub level: u8,
    /// Nombre d'entrées (sens propre au genre).
    pub count: u32,
    /// Objet propriétaire.
    pub object: u64,
    /// Génération d'écriture, égale à la naissance du pointeur.
    pub generation: u64,
}

impl NodeHeader {
    /// Lit l'en-tête d'un bloc (genre 3, 4 ou 5 seulement).
    pub fn read(block: &Block) -> Result<Self, FormatError> {
        let mut r = Reader::new(block);
        let kind = match r.u8()? {
            3 => BlockKind::ObjectNode,
            4 => BlockKind::ExtentTree,
            5 => BlockKind::DirTree,
            _ => return Err(FormatError::BadKind),
        };
        let level = r.u8()?;
        r.zeros(2)?;
        let count = r.u32()?;
        let object = r.u64()?;
        let generation = r.u64()?;
        r.zeros(8)?;
        Ok(Self {
            kind,
            level,
            count,
            object,
            generation,
        })
    }

    /// Écrit l'en-tête au début du bloc.
    pub fn write(&self, block: &mut Block) -> Result<(), FormatError> {
        let mut w = Writer::new(block);
        w.u8(self.kind as u8)?;
        w.u8(self.level)?;
        w.u16(0)?;
        w.u32(self.count)?;
        w.u64(self.object)?;
        w.u64(self.generation)?;
        w.u64(0)
    }

    /// Accord de l'en-tête avec le pointeur qui désigne le bloc et l'objet
    /// attendu : genre, niveau, génération d'écriture = naissance, objet.
    pub fn check(&self, ptr: &Pointer, object: u64) -> Result<(), FormatError> {
        if self.kind != ptr.kind
            || self.level != ptr.level
            || self.generation != ptr.birth
            || self.object != object
        {
            return Err(FormatError::HeaderMismatch);
        }
        Ok(())
    }
}
