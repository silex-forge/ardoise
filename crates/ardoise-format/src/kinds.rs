//! Genres de blocs, d'objets et de domaines.

use crate::FormatError;

/// Genre d'un bloc (conception 5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BlockKind {
    /// Superbloc.
    Superblock = 1,
    /// Bloc de la table des objets (radix).
    ObjectTable = 2,
    /// Nœud d'objet.
    ObjectNode = 3,
    /// Nœud d'arbre d'étendues.
    ExtentTree = 4,
    /// Nœud d'arbre de dossier.
    DirTree = 5,
    /// Bloc de radix de la carte d'espace.
    SpaceMap = 6,
    /// Bloc de bits de la carte d'espace.
    Bitmap = 7,
    /// Données.
    Data = 8,
}

impl BlockKind {
    /// Genre qu'un pointeur peut désigner (2 à 7).
    pub fn from_pointer_byte(b: u8) -> Result<Self, FormatError> {
        Ok(match b {
            2 => Self::ObjectTable,
            3 => Self::ObjectNode,
            4 => Self::ExtentTree,
            5 => Self::DirTree,
            6 => Self::SpaceMap,
            7 => Self::Bitmap,
            _ => return Err(FormatError::BadKind),
        })
    }
}

/// Genre d'un objet (conception 5.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ObjectKind {
    /// Fichier.
    File = 1,
    /// Dossier.
    Directory = 2,
    /// Table des domaines (objet 1).
    DomainTable = 3,
    /// Table des clés (objet 4, 0.19.0).
    KeyTable = 4,
}

impl ObjectKind {
    /// Décode un genre d'objet.
    pub fn from_byte(b: u8) -> Result<Self, FormatError> {
        Ok(match b {
            1 => Self::File,
            2 => Self::Directory,
            3 => Self::DomainTable,
            4 => Self::KeyTable,
            _ => return Err(FormatError::BadObjectKind),
        })
    }
}

/// Genre d'un domaine de quota (conception 5.11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DomainKind {
    /// Système, sans limite.
    System = 0,
    /// Configuration d'une application.
    Config = 1,
    /// Cache d'une application (vidable).
    Cache = 2,
    /// Données d'une application.
    Data = 3,
    /// Fichiers de l'utilisateur.
    User = 4,
}

impl DomainKind {
    /// Décode un genre de domaine.
    pub fn from_byte(b: u8) -> Result<Self, FormatError> {
        Ok(match b {
            0 => Self::System,
            1 => Self::Config,
            2 => Self::Cache,
            3 => Self::Data,
            4 => Self::User,
            _ => return Err(FormatError::BadDomainKind),
        })
    }
}
