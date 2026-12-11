//! Nœud d'objet (genre 3, conception 5.9).

use alloc::vec::Vec;

use crate::codec::{Reader, Writer};
use crate::{
    BLOCK_SIZE, BLOCK_SIZE_U64, Block, BlockKind, DOMAIN_SIZE, EXTENT_SIZE, Extent,
    FIRST_USER_OBJECT, FormatError, MAX_DIR_ENTRIES, MAX_FILE_BLOCKS, MAX_INLINE, MAX_NODE_EXTENTS,
    MAX_TREE_DEPTH, NODE_PAYLOAD_LEN, NodeHeader, OBJ_DOMAINS, OBJ_ROOT, OBJECT_ID_LIMIT,
    ObjectKind, POINTER_SIZE, Pointer,
};

/// Contenu d'un nœud, selon son rangement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeContent {
    /// Rangement 0 : données en ligne (≤ 3 072 octets).
    Inline(Vec<u8>),
    /// Rangement 1 : jusqu'à 96 étendues.
    Extents(Vec<Extent>),
    /// Rangement 2 : racine d'un arbre d'étendues.
    ExtentTree(Pointer),
    /// Rangement 3 : racine d'un arbre de dossier (nulle si vide).
    Directory(Option<Pointer>),
}

impl NodeContent {
    const fn storage(&self) -> u8 {
        match self {
            Self::Inline(_) => 0,
            Self::Extents(_) => 1,
            Self::ExtentTree(_) => 2,
            Self::Directory(_) => 3,
        }
    }
}

/// Nœud d'objet décodé et validé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectNode {
    /// Identifiant de l'objet (dans l'en-tête).
    pub id: u64,
    /// Génération d'écriture (dans l'en-tête).
    pub generation: u64,
    /// Genre.
    pub kind: ObjectKind,
    /// Domaine de quota.
    pub domain: u32,
    /// Taille : octets (fichier, table) ou entrées (dossier).
    pub size: u64,
    /// Création (ns UTC).
    pub created: u64,
    /// Modification (ns UTC), ≥ création.
    pub modified: u64,
    /// Dossier parent (0 pour la racine et la table des domaines).
    pub parent: u64,
    /// Blocs comptés à l'objet (au moins le nœud).
    pub blocks: u64,
    /// Contenu.
    pub content: NodeContent,
}

/// Nombre de blocs nécessaires à `size` octets.
#[must_use]
pub fn blocks_for(size: u64) -> u64 {
    size.div_ceil(BLOCK_SIZE_U64)
}

/// Vérifie qu'une suite d'étendues est triée, sans chevauchement logique,
/// et ne dépasse pas `limit` blocs logiques.
pub fn check_extent_order(extents: &[Extent], limit: u64) -> Result<(), FormatError> {
    let mut end = 0u64;
    for e in extents {
        // `end` part de 0 : la première étendue ne peut pas chevaucher.
        if u64::from(e.logical) < end {
            return Err(FormatError::ExtentsOverlap);
        }
        end = e.logical_end();
        if end > limit {
            return Err(FormatError::ExtentBeyondSize);
        }
    }
    Ok(())
}

impl ObjectNode {
    /// Vérifie chaque règle propre au nœud.
    pub fn validate(&self) -> Result<(), FormatError> {
        // Identité et place dans l'arbre.
        let ordinary = self.id >= FIRST_USER_OBJECT && self.id < OBJECT_ID_LIMIT;
        if !(ordinary || self.id == OBJ_DOMAINS || self.id == OBJ_ROOT) {
            return Err(FormatError::BadObjectId);
        }
        let kind_ok = match self.id {
            OBJ_DOMAINS => self.kind == ObjectKind::DomainTable && self.domain == 0,
            OBJ_ROOT => self.kind == ObjectKind::Directory && self.domain == 0,
            _ => self.kind != ObjectKind::DomainTable,
        };
        if !kind_ok {
            return Err(FormatError::BadObjectKind);
        }
        let parent_ok = if ordinary {
            self.parent != self.id
                && (self.parent == OBJ_ROOT
                    || (self.parent >= FIRST_USER_OBJECT && self.parent < OBJECT_ID_LIMIT))
        } else {
            self.parent == 0
        };
        if !parent_ok {
            return Err(FormatError::BadParent);
        }
        if self.modified < self.created {
            return Err(FormatError::BadTimes);
        }
        if self.blocks == 0 {
            return Err(FormatError::BadSize);
        }
        // Contenu.
        let is_dir = self.kind == ObjectKind::Directory;
        if is_dir != matches!(self.content, NodeContent::Directory(_)) {
            return Err(FormatError::BadStorage);
        }
        if !is_dir {
            if blocks_for(self.size) > MAX_FILE_BLOCKS {
                return Err(FormatError::BadSize);
            }
            if self.kind == ObjectKind::DomainTable
                && (self.size == 0 || !self.size.is_multiple_of(DOMAIN_SIZE as u64))
            {
                return Err(FormatError::BadSize);
            }
        }
        // Copie sur écriture : rien de ce que le nœud désigne n'est plus
        // jeune que lui.
        let young = match &self.content {
            NodeContent::Extents(list) => list.iter().any(|e| e.birth > self.generation),
            NodeContent::ExtentTree(root) => root.birth > self.generation,
            NodeContent::Directory(root) => root.is_some_and(|r| r.birth > self.generation),
            NodeContent::Inline(_) => false,
        };
        if young {
            return Err(FormatError::BadBirth);
        }
        let inline_size = self.size <= MAX_INLINE as u64;
        match &self.content {
            NodeContent::Inline(data) => {
                if !inline_size || data.len() as u64 != self.size {
                    return Err(FormatError::BadSize);
                }
            }
            NodeContent::Extents(list) => {
                if inline_size {
                    return Err(FormatError::BadSize);
                }
                if list.len() > MAX_NODE_EXTENTS {
                    return Err(FormatError::BadEntryCount);
                }
                check_extent_order(list, blocks_for(self.size))?;
            }
            NodeContent::ExtentTree(root) => {
                if inline_size {
                    return Err(FormatError::BadSize);
                }
                check_tree_root(root, BlockKind::ExtentTree)?;
            }
            NodeContent::Directory(root) => {
                if self.size > MAX_DIR_ENTRIES || root.is_none() != (self.size == 0) {
                    return Err(FormatError::BadSize);
                }
                if let Some(root) = root {
                    check_tree_root(root, BlockKind::DirTree)?;
                }
            }
        }
        Ok(())
    }

    /// Encode le nœud après l'avoir validé.
    pub fn encode(&self) -> Result<Block, FormatError> {
        self.validate()?;
        let mut b = [0u8; BLOCK_SIZE];
        let count = match &self.content {
            NodeContent::Extents(list) => {
                u32::try_from(list.len()).map_err(|_| FormatError::BadEntryCount)?
            }
            _ => 0,
        };
        NodeHeader {
            kind: BlockKind::ObjectNode,
            level: 0,
            count,
            object: self.id,
            generation: self.generation,
        }
        .write(&mut b)?;
        let mut w = Writer::new(&mut b);
        w.skip(crate::HEADER_SIZE)?;
        w.u8(self.kind as u8)?;
        w.u8(self.content.storage())?;
        w.u16(0)?;
        w.u32(self.domain)?;
        w.u64(self.size)?;
        w.u64(self.created)?;
        w.u64(self.modified)?;
        w.u64(self.parent)?;
        w.u64(self.blocks)?;
        w.skip(16)?;
        match &self.content {
            NodeContent::Inline(data) => w.put(data)?,
            NodeContent::Extents(list) => {
                for e in list {
                    w.put(&e.encode())?;
                }
            }
            NodeContent::ExtentTree(root) => w.put(&Pointer::encode(Some(root)))?,
            NodeContent::Directory(root) => w.put(&Pointer::encode(root.as_ref()))?,
        }
        Ok(b)
    }

    /// Décode et valide un nœud (sans le comparer à son pointeur : voir
    /// [`NodeHeader::check`]).
    pub fn decode(block: &Block) -> Result<Self, FormatError> {
        let h = NodeHeader::read(block)?;
        if h.kind != BlockKind::ObjectNode {
            return Err(FormatError::BadKind);
        }
        if h.level != 0 {
            return Err(FormatError::BadLevel);
        }
        let mut r = Reader::new(block);
        r.take(crate::HEADER_SIZE)?;
        let kind = ObjectKind::from_byte(r.u8()?)?;
        let storage = r.u8()?;
        if r.u16()? != 0 {
            return Err(FormatError::BadFlags);
        }
        let domain = r.u32()?;
        let size = r.u64()?;
        let created = r.u64()?;
        let modified = r.u64()?;
        let parent = r.u64()?;
        let blocks = r.u64()?;
        r.zeros(16)?;
        let mut payload = Reader::new(r.take(NODE_PAYLOAD_LEN)?);
        r.zero_tail()?;
        let content = match storage {
            0 => {
                if h.count != 0 || size > MAX_INLINE as u64 {
                    return Err(FormatError::BadSize);
                }
                // `size` ≤ 3 072 : la conversion ne peut pas échouer.
                let n = usize::try_from(size).map_err(|_| FormatError::BadSize)?;
                NodeContent::Inline(payload.take(n)?.to_vec())
            }
            1 => {
                let n = usize::try_from(h.count).map_err(|_| FormatError::BadEntryCount)?;
                if n > MAX_NODE_EXTENTS {
                    return Err(FormatError::BadEntryCount);
                }
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    list.push(Extent::decode(&payload.array::<EXTENT_SIZE>()?)?);
                }
                NodeContent::Extents(list)
            }
            2 | 3 => {
                if h.count != 0 {
                    return Err(FormatError::BadEntryCount);
                }
                let root = Pointer::decode(&payload.array::<POINTER_SIZE>()?)?;
                if storage == 2 {
                    NodeContent::ExtentTree(root.ok_or(FormatError::MissingPointer)?)
                } else {
                    NodeContent::Directory(root)
                }
            }
            _ => return Err(FormatError::BadStorage),
        };
        payload.zero_tail()?;
        let node = Self {
            id: h.object,
            generation: h.generation,
            kind,
            domain,
            size,
            created,
            modified,
            parent,
            blocks,
            content,
        };
        node.validate()?;
        Ok(node)
    }
}

/// Racine d'arbre B+ : genre attendu, niveau < 8.
fn check_tree_root(root: &Pointer, kind: BlockKind) -> Result<(), FormatError> {
    if root.kind != kind {
        return Err(FormatError::BadKind);
    }
    if root.level >= MAX_TREE_DEPTH {
        return Err(FormatError::BadLevel);
    }
    Ok(())
}
