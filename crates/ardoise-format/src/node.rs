//! Nœud d'objet (genre 3, conception 5.9).

use alloc::vec::Vec;

use crate::codec::{Reader, Writer};
use crate::extent::sealed_list;
use crate::{
    BLOCK_SIZE, BLOCK_SIZE_U64, Block, BlockKind, DOMAIN_SIZE, Extent, FIRST_USER_OBJECT,
    FormatError, KEY_TABLE_SIZE, MAX_DIR_ENTRIES, MAX_FILE_BLOCKS, MAX_INLINE, MAX_INLINE_SEALED,
    MAX_NODE_EXTENTS, MAX_NODE_EXTENTS_SEALED, MAX_TREE_DEPTH, NODE_PAYLOAD_LEN, NodeHeader,
    OBJ_DOMAINS, OBJ_KEYS, OBJ_ROOT, OBJECT_ID_LIMIT, OBJECT_NONCE_LEN, ObjectKind, POINTER_SIZE,
    Pointer, SEAL_LEN,
};

/// Drapeau 0 d'un nœud : objet chiffré (5.13, 0.19.0).
const ENCRYPTED: u16 = 1;
/// Drapeau 1 d'un nœud : heures UTC, 0 = inconnue (0.20.0, sous
/// [`crate::INCOMPAT_DATES`]).
const DATED: u16 = 2;

/// Dates d'un objet, telles qu'un lecteur peut les croire : `None` quand
/// elle est inconnue (horloge sans heure UTC à l'écriture, ou nœud d'avant
/// 0.20.0, dont les heures comptaient depuis le démarrage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dates {
    /// Création (ns depuis 1970, UTC).
    pub created: Option<u64>,
    /// Dernière modification (ns depuis 1970, UTC).
    pub modified: Option<u64>,
}

impl Dates {
    /// Deux dates inconnues.
    pub const UNKNOWN: Self = Self {
        created: None,
        modified: None,
    };
}

/// Une heure rangée : 0 est inconnue.
const fn known(time: u64) -> Option<u64> {
    if time == 0 { None } else { Some(time) }
}

/// Contenu d'un nœud, selon son rangement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeContent {
    /// Rangement 0 : données en ligne (≤ 3 072 octets). Pour un objet
    /// chiffré : le chiffré (≤ 3 032 octets), puis son nonce et son
    /// étiquette, tels qu'ils sont rangés.
    Inline(Vec<u8>),
    /// Rangement 1 : jusqu'à 96 étendues (42 scellées).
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
    /// Création : ns UTC, 0 inconnue, si [`Self::dated`] ; sinon heure
    /// d'avant 0.20.0, sans repère.
    pub created: u64,
    /// Modification, de même ; ≥ création pour un nœud non daté (un nœud
    /// daté n'impose pas d'ordre : une horloge recule).
    pub modified: u64,
    /// Dossier parent (0 pour la racine et la table des domaines).
    pub parent: u64,
    /// Blocs comptés à l'objet (au moins le nœud).
    pub blocks: u64,
    /// Drapeau 1 (0.20.0) : heures UTC, 0 = inconnue.
    pub dated: bool,
    /// Nonce de l'objet (octets 80..96), si l'objet est chiffré (drapeau
    /// 0) : aléa propre au fichier, entrée de la dérivation de sa clé.
    /// Seul un fichier se chiffre (les noms restent en clair, étape 1).
    pub object_nonce: Option<[u8; OBJECT_NONCE_LEN]>,
    /// Contenu.
    pub content: NodeContent,
}

/// Plus grandes données en ligne d'un objet, chiffré ou non.
#[must_use]
pub const fn max_inline(encrypted: bool) -> usize {
    if encrypted {
        MAX_INLINE_SEALED
    } else {
        MAX_INLINE
    }
}

/// Plus d'étendues rangées dans le nœud d'un objet, chiffré ou non.
#[must_use]
pub const fn max_node_extents(encrypted: bool) -> usize {
    if encrypted {
        MAX_NODE_EXTENTS_SEALED
    } else {
        MAX_NODE_EXTENTS
    }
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
    /// Les dates que ce nœud permet de croire.
    #[must_use]
    pub const fn dates(&self) -> Dates {
        if self.dated {
            Dates {
                created: known(self.created),
                modified: known(self.modified),
            }
        } else {
            Dates::UNKNOWN
        }
    }

    /// Vérifie chaque règle propre au nœud.
    pub fn validate(&self) -> Result<(), FormatError> {
        // Identité et place dans l'arbre.
        let ordinary = self.id >= FIRST_USER_OBJECT && self.id < OBJECT_ID_LIMIT;
        if !(ordinary || self.id == OBJ_DOMAINS || self.id == OBJ_ROOT || self.id == OBJ_KEYS) {
            return Err(FormatError::BadObjectId);
        }
        let kind_ok = match self.id {
            OBJ_DOMAINS => self.kind == ObjectKind::DomainTable && self.domain == 0,
            OBJ_ROOT => self.kind == ObjectKind::Directory && self.domain == 0,
            OBJ_KEYS => self.kind == ObjectKind::KeyTable && self.domain == 0,
            _ => !matches!(self.kind, ObjectKind::DomainTable | ObjectKind::KeyTable),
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
        if !self.dated && self.modified < self.created {
            return Err(FormatError::BadTimes);
        }
        if self.blocks == 0 {
            return Err(FormatError::BadSize);
        }
        // Seuls un fichier (contenu chiffré) ou un dossier ordinaire (noms
        // chiffrés, 0.21.0) se chiffrent, sous un nonce non nul.
        let encrypted = self.object_nonce.is_some();
        let sealable = matches!(self.kind, ObjectKind::File | ObjectKind::Directory) && ordinary;
        if self
            .object_nonce
            .is_some_and(|n| !sealable || n == [0; OBJECT_NONCE_LEN])
        {
            return Err(FormatError::BadFlags);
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
            if self.kind == ObjectKind::KeyTable && self.size != KEY_TABLE_SIZE as u64 {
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
        let inline_size = self.size <= max_inline(encrypted) as u64;
        let seal = if encrypted { SEAL_LEN } else { 0 };
        match &self.content {
            NodeContent::Inline(data) => {
                if !inline_size || data.len() as u64 != self.size.saturating_add(seal as u64) {
                    return Err(FormatError::BadSize);
                }
            }
            NodeContent::Extents(list) => {
                if inline_size {
                    return Err(FormatError::BadSize);
                }
                if list.len() > max_node_extents(encrypted) {
                    return Err(FormatError::BadEntryCount);
                }
                if !list.is_empty() && sealed_list(list)? != encrypted {
                    return Err(FormatError::BadFlags);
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
        let encrypted = if self.object_nonce.is_some() {
            ENCRYPTED
        } else {
            0
        };
        let dated = if self.dated { DATED } else { 0 };
        w.u16(encrypted | dated)?;
        w.u32(self.domain)?;
        w.u64(self.size)?;
        w.u64(self.created)?;
        w.u64(self.modified)?;
        w.u64(self.parent)?;
        w.u64(self.blocks)?;
        w.put(&self.object_nonce.unwrap_or_default())?;
        match &self.content {
            NodeContent::Inline(data) => w.put(data)?,
            NodeContent::Extents(list) => {
                for e in list {
                    e.write(&mut w)?;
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
        let flags = r.u16()?;
        if flags & !(ENCRYPTED | DATED) != 0 {
            return Err(FormatError::BadFlags);
        }
        let encrypted = flags & ENCRYPTED != 0;
        let dated = flags & DATED != 0;
        let domain = r.u32()?;
        let size = r.u64()?;
        let created = r.u64()?;
        let modified = r.u64()?;
        let parent = r.u64()?;
        let blocks = r.u64()?;
        let object_nonce = if encrypted {
            Some(r.array::<OBJECT_NONCE_LEN>()?)
        } else {
            r.zeros(OBJECT_NONCE_LEN)?;
            None
        };
        let mut payload = Reader::new(r.take(NODE_PAYLOAD_LEN)?);
        r.zero_tail()?;
        let content = match storage {
            0 => {
                if h.count != 0 || size > max_inline(encrypted) as u64 {
                    return Err(FormatError::BadSize);
                }
                // `size` ≤ 3 072 : la conversion ne peut pas échouer.
                let n = usize::try_from(size).map_err(|_| FormatError::BadSize)?;
                let stored = n.saturating_add(if encrypted { SEAL_LEN } else { 0 });
                NodeContent::Inline(payload.take(stored)?.to_vec())
            }
            1 => {
                let n = usize::try_from(h.count).map_err(|_| FormatError::BadEntryCount)?;
                if n > max_node_extents(encrypted) {
                    return Err(FormatError::BadEntryCount);
                }
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    list.push(Extent::read(&mut payload)?);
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
            dated,
            object_nonce,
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
