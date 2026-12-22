//! Nœuds des arbres B+ : étendues (genre 4) et dossiers (genre 5),
//! conception 5.10.

use alloc::vec::Vec;

use crate::codec::{Reader, Writer};
use crate::extent::sealed_list;
use crate::node::check_extent_order;
use crate::{
    BLOCK_SIZE, Block, BlockKind, EXTENT_INNER_MAX, EXTENT_LEAF_MAX, EXTENT_LEAF_MAX_SEALED,
    Extent, FIRST_USER_OBJECT, FormatError, HEADER_SIZE, MAX_TREE_DEPTH, NodeHeader,
    OBJECT_ID_LIMIT, ObjectKind, POINTER_SIZE, Pointer, validate_any_name,
};

/// Nœud d'arbre d'étendues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtentNode {
    /// Feuille : 1 à 127 étendues triées, ou 1 à 56 étendues scellées
    /// (objet chiffré, 0.19.0) ; jamais les deux.
    Leaf(Vec<Extent>),
    /// Interne : 2 à 101 couples (premier bloc logique du sous-arbre, enfant).
    Inner(Vec<(u32, Pointer)>),
}

/// Entrée de feuille de dossier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// Nom (1 à 255 octets valides).
    pub name: Vec<u8>,
    /// Objet désigné (≥ 16).
    pub object: u64,
    /// Genre de l'objet : fichier ou dossier.
    pub kind: ObjectKind,
}

/// Nœud d'arbre de dossier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirNode {
    /// Feuille : entrées triées par nom.
    Leaf(Vec<DirEntry>),
    /// Interne : au moins 2 couples (plus petit nom du sous-arbre, enfant).
    Inner(Vec<(Vec<u8>, Pointer)>),
}

/// Taille d'une entrée de feuille de dossier pour un nom de `len` octets :
/// objet (8), genre (1), longueur (2), nom.
#[must_use]
pub const fn dir_leaf_entry_size(len: usize) -> usize {
    11usize.saturating_add(len)
}

/// Taille d'une entrée interne de dossier pour un nom de `len` octets :
/// longueur (2), nom, pointeur (32).
#[must_use]
pub const fn dir_inner_entry_size(len: usize) -> usize {
    (2 + POINTER_SIZE).saturating_add(len)
}

/// Place disponible pour les entrées d'un nœud.
pub const NODE_SPACE: usize = BLOCK_SIZE - HEADER_SIZE;

fn check_level(level: u8) -> Result<(), FormatError> {
    if level >= MAX_TREE_DEPTH {
        Err(FormatError::BadLevel)
    } else {
        Ok(())
    }
}

fn check_child(
    p: &Pointer,
    kind: BlockKind,
    level: u8,
    generation: u64,
) -> Result<(), FormatError> {
    if p.kind != kind {
        return Err(FormatError::BadKind);
    }
    if Some(p.level) != level.checked_sub(1) {
        return Err(FormatError::BadLevel);
    }
    // Copie sur écriture : un enfant n'est jamais plus jeune que le nœud qui
    // le désigne (réécrire l'enfant réécrit le chemin jusqu'à la racine).
    if p.birth > generation {
        return Err(FormatError::BadBirth);
    }
    Ok(())
}

/// Un nœud interne a au moins deux enfants (un seul : la hauteur est de
/// trop) et au plus `max`.
fn check_inner_count(n: usize, max: usize) -> Result<(), FormatError> {
    if n < 2 {
        return Err(FormatError::BadEntryCount);
    }
    if n > max {
        return Err(FormatError::NodeOverflow);
    }
    Ok(())
}

fn header(
    kind: BlockKind,
    level: u8,
    count: usize,
    object: u64,
    generation: u64,
) -> Result<NodeHeader, FormatError> {
    Ok(NodeHeader {
        kind,
        level,
        count: u32::try_from(count).map_err(|_| FormatError::BadEntryCount)?,
        object,
        generation,
    })
}

fn read_header(block: &Block, kind: BlockKind) -> Result<(NodeHeader, usize), FormatError> {
    let h = NodeHeader::read(block)?;
    if h.kind != kind {
        return Err(FormatError::BadKind);
    }
    check_level(h.level)?;
    let n = usize::try_from(h.count).map_err(|_| FormatError::BadEntryCount)?;
    if n == 0 {
        return Err(FormatError::BadEntryCount);
    }
    Ok((h, n))
}

impl ExtentNode {
    /// Vérifie le nœud, de niveau `level`, écrit à la génération
    /// `generation`.
    pub fn validate(&self, level: u8, generation: u64) -> Result<(), FormatError> {
        check_level(level)?;
        match self {
            Self::Leaf(list) => {
                if level != 0 {
                    return Err(FormatError::BadLevel);
                }
                if list.is_empty() {
                    return Err(FormatError::BadEntryCount);
                }
                let max = if sealed_list(list)? {
                    EXTENT_LEAF_MAX_SEALED
                } else {
                    EXTENT_LEAF_MAX
                };
                if list.len() > max {
                    return Err(FormatError::NodeOverflow);
                }
                if list.iter().any(|e| e.birth > generation) {
                    return Err(FormatError::BadBirth);
                }
                check_extent_order(list, u64::MAX)
            }
            Self::Inner(list) => {
                check_inner_count(list.len(), EXTENT_INNER_MAX)?;
                for (i, (key, child)) in list.iter().enumerate() {
                    check_child(child, BlockKind::ExtentTree, level, generation)?;
                    if i > 0 && list.get(i.saturating_sub(1)).is_some_and(|(k, _)| k >= key) {
                        return Err(FormatError::KeysOutOfOrder);
                    }
                }
                Ok(())
            }
        }
    }

    /// Encode le nœud (objet propriétaire, génération d'écriture, niveau).
    pub fn encode(&self, object: u64, generation: u64, level: u8) -> Result<Block, FormatError> {
        self.validate(level, generation)?;
        let mut b = [0u8; BLOCK_SIZE];
        let count = match self {
            Self::Leaf(l) => l.len(),
            Self::Inner(l) => l.len(),
        };
        header(BlockKind::ExtentTree, level, count, object, generation)?.write(&mut b)?;
        let mut w = Writer::new(&mut b);
        w.skip(HEADER_SIZE)?;
        match self {
            Self::Leaf(list) => {
                for e in list {
                    e.write(&mut w)?;
                }
            }
            Self::Inner(list) => {
                for (key, child) in list {
                    w.u32(*key)?;
                    w.u32(0)?;
                    w.put(&Pointer::encode(Some(child)))?;
                }
            }
        }
        Ok(b)
    }

    /// Décode et valide un nœud.
    pub fn decode(block: &Block) -> Result<(NodeHeader, Self), FormatError> {
        let (h, n) = read_header(block, BlockKind::ExtentTree)?;
        let mut r = Reader::new(block);
        r.take(HEADER_SIZE)?;
        let node = if h.level == 0 {
            if n > EXTENT_LEAF_MAX {
                return Err(FormatError::BadEntryCount);
            }
            let mut list = Vec::with_capacity(n);
            for _ in 0..n {
                list.push(Extent::read(&mut r)?);
            }
            Self::Leaf(list)
        } else {
            if n > EXTENT_INNER_MAX {
                return Err(FormatError::BadEntryCount);
            }
            let mut list = Vec::with_capacity(n);
            for _ in 0..n {
                let key = r.u32()?;
                r.zeros(4)?;
                let child = Pointer::decode(&r.array::<POINTER_SIZE>()?)?
                    .ok_or(FormatError::MissingPointer)?;
                list.push((key, child));
            }
            Self::Inner(list)
        };
        r.zero_tail()?;
        node.validate(h.level, h.generation)?;
        Ok((h, node))
    }
}

/// Noms valides, strictement croissants, et place totale dans un nœud.
fn check_keys<'a>(keys: impl Iterator<Item = (&'a [u8], usize)>) -> Result<(), FormatError> {
    let mut used = 0usize;
    let mut prev: Option<&[u8]> = None;
    for (name, size) in keys {
        validate_any_name(name)?;
        if prev.is_some_and(|p| p >= name) {
            return Err(FormatError::KeysOutOfOrder);
        }
        prev = Some(name);
        used = used.saturating_add(size);
        if used > NODE_SPACE {
            return Err(FormatError::NodeOverflow);
        }
    }
    Ok(())
}

impl DirNode {
    /// Vérifie le nœud, de niveau `level`, écrit à la génération
    /// `generation`.
    pub fn validate(&self, level: u8, generation: u64) -> Result<(), FormatError> {
        check_level(level)?;
        match self {
            Self::Leaf(list) => {
                if level != 0 {
                    return Err(FormatError::BadLevel);
                }
                if list.is_empty() {
                    return Err(FormatError::BadEntryCount);
                }
                check_keys(
                    list.iter()
                        .map(|e| (e.name.as_slice(), dir_leaf_entry_size(e.name.len()))),
                )?;
                for e in list {
                    if e.object < FIRST_USER_OBJECT || e.object >= OBJECT_ID_LIMIT {
                        return Err(FormatError::BadObjectId);
                    }
                    if e.kind == ObjectKind::DomainTable {
                        return Err(FormatError::BadObjectKind);
                    }
                }
            }
            Self::Inner(list) => {
                check_inner_count(list.len(), usize::MAX)?;
                check_keys(
                    list.iter()
                        .map(|(n, _)| (n.as_slice(), dir_inner_entry_size(n.len()))),
                )?;
                for (_, child) in list {
                    check_child(child, BlockKind::DirTree, level, generation)?;
                }
            }
        }
        Ok(())
    }

    /// Encode le nœud (objet propriétaire, génération d'écriture, niveau).
    pub fn encode(&self, object: u64, generation: u64, level: u8) -> Result<Block, FormatError> {
        self.validate(level, generation)?;
        let mut b = [0u8; BLOCK_SIZE];
        let count = match self {
            Self::Leaf(l) => l.len(),
            Self::Inner(l) => l.len(),
        };
        header(BlockKind::DirTree, level, count, object, generation)?.write(&mut b)?;
        let mut w = Writer::new(&mut b);
        w.skip(HEADER_SIZE)?;
        match self {
            Self::Leaf(list) => {
                for e in list {
                    w.u64(e.object)?;
                    w.u8(e.kind as u8)?;
                    w.u16(u16::try_from(e.name.len()).map_err(|_| FormatError::BadName)?)?;
                    w.put(&e.name)?;
                }
            }
            Self::Inner(list) => {
                for (name, child) in list {
                    w.u16(u16::try_from(name.len()).map_err(|_| FormatError::BadName)?)?;
                    w.put(name)?;
                    w.put(&Pointer::encode(Some(child)))?;
                }
            }
        }
        Ok(b)
    }

    /// Décode et valide un nœud.
    pub fn decode(block: &Block) -> Result<(NodeHeader, Self), FormatError> {
        let (h, n) = read_header(block, BlockKind::DirTree)?;
        // Une entrée fait au moins 12 octets : borne avant toute allocation.
        // La longueur d'un nom tient sur 16 bits (place des noms chiffrés,
        // 5.13) ; lue, elle ne pilote aucune allocation au-delà du bloc.
        if n > NODE_SPACE.checked_div(dir_leaf_entry_size(1)).unwrap_or(0) {
            return Err(FormatError::BadEntryCount);
        }
        let mut r = Reader::new(block);
        r.take(HEADER_SIZE)?;
        let node = if h.level == 0 {
            let mut list = Vec::with_capacity(n);
            for _ in 0..n {
                let object = r.u64()?;
                let kind = ObjectKind::from_byte(r.u8()?)?;
                let len = usize::from(r.u16()?);
                let name = r.take(len)?.to_vec();
                list.push(DirEntry { name, object, kind });
            }
            Self::Leaf(list)
        } else {
            let mut list = Vec::with_capacity(n);
            for _ in 0..n {
                let len = usize::from(r.u16()?);
                let name = r.take(len)?.to_vec();
                let child = Pointer::decode(&r.array::<POINTER_SIZE>()?)?
                    .ok_or(FormatError::MissingPointer)?;
                list.push((name, child));
            }
            Self::Inner(list)
        };
        r.zero_tail()?;
        node.validate(h.level, h.generation)?;
        Ok((h, node))
    }
}
