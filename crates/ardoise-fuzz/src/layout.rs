//! Carte d'une image saine : chaque bloc atteint, son genre, et l'endroit
//! (dans son parent) où vit sa somme. Sert à muter un champ puis à
//! recalculer les sommes jusqu'au superbloc, pour que la mutation passe
//! les sommes et atteigne les vérifications de structure.

use std::collections::BTreeMap;

use ardoise_core::MemDevice;
use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    BLOCK_SIZE, Block, DirNode, ExtentNode, NodeContent, ObjectNode, Pointer, RADIX_FANOUT,
    Superblock, positions, radix_entry,
};

/// Genre d'un élément de l'image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemKind {
    /// Bloc de la table des objets.
    ObjectTable,
    /// Nœud d'objet ordinaire ou racine.
    ObjectNode,
    /// Nœud de la table des domaines.
    DomainNode,
    /// Nœud d'arbre d'étendues.
    ExtentTree,
    /// Nœud d'arbre de dossier.
    DirTree,
    /// Bloc de radix de la carte.
    SpaceMap,
    /// Bloc de bits.
    Bitmap,
    /// Données d'une étendue.
    Data,
}

/// Où vit la somme d'un élément.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    /// Pointeur d'un superbloc, à cet octet (dans chaque copie valide).
    Superblock(usize),
    /// Pointeur à cet octet du bloc parent.
    Pointer(u64, usize),
    /// Étendue à cet octet du bloc parent.
    Extent(u64, usize),
}

/// Élément de l'image : premier bloc, longueur, genre, parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    /// Premier bloc.
    pub block: u64,
    /// Nombre de blocs (1 sauf pour les données).
    pub len: u64,
    /// Genre.
    pub kind: ItemKind,
    /// Emplacement de sa somme.
    pub parent: Parent,
}

/// Carte d'une image.
#[derive(Clone, Debug)]
pub struct Layout {
    /// Taille du volume.
    pub total: u64,
    /// Positions des copies valides du superbloc.
    pub superblocks: Vec<u64>,
    /// Éléments, par premier bloc.
    pub items: BTreeMap<u64, Item>,
}

fn block(dev: &MemDevice, b: u64) -> Block {
    dev.block(b).copied().unwrap_or([0; BLOCK_SIZE])
}

impl Layout {
    /// Carte d'une image saine (construite par `build`).
    ///
    /// # Panics
    /// Si l'image n'est pas saine : c'est un banc de test.
    #[must_use]
    pub fn of(dev: &MemDevice) -> Self {
        let total = dev.block_count_u64();
        let mut superblocks = Vec::new();
        let mut sb: Option<Superblock> = None;
        for p in positions(total) {
            if let Ok(s) = Superblock::decode(&block(dev, p), p, total) {
                superblocks.push(p);
                sb = Some(s);
            }
        }
        let sb = sb.expect("image saine");
        let mut l = Self {
            total,
            superblocks,
            items: BTreeMap::new(),
        };
        l.radix(
            dev,
            sb.object_table,
            Parent::Superblock(64),
            ItemKind::ObjectTable,
        );
        l.radix(
            dev,
            sb.space_map,
            Parent::Superblock(96),
            ItemKind::SpaceMap,
        );
        l
    }

    fn add(&mut self, p: &Pointer, kind: ItemKind, parent: Parent) {
        self.items.insert(
            p.block,
            Item {
                block: p.block,
                len: 1,
                kind,
                parent,
            },
        );
    }

    fn radix(&mut self, dev: &MemDevice, root: Pointer, parent: Parent, kind: ItemKind) {
        let mut stack = vec![(root, parent)];
        while let Some((p, parent)) = stack.pop() {
            self.add(&p, kind, parent);
            let b = block(dev, p.block);
            for i in 0..RADIX_FANOUT {
                let Ok(Some(child)) = radix_entry(&b, i) else {
                    continue;
                };
                let at = Parent::Pointer(p.block, 32 + (i as usize) * 32);
                if p.level > 0 {
                    stack.push((child, at));
                } else if kind == ItemKind::SpaceMap {
                    self.add(&child, ItemKind::Bitmap, at);
                } else {
                    self.node(dev, child, at);
                }
            }
        }
    }

    fn node(&mut self, dev: &MemDevice, p: Pointer, parent: Parent) {
        let b = block(dev, p.block);
        let node = ObjectNode::decode(&b).expect("nœud sain");
        let kind = if node.id == 1 {
            ItemKind::DomainNode
        } else {
            ItemKind::ObjectNode
        };
        self.add(&p, kind, parent);
        match &node.content {
            NodeContent::Inline(_) => {}
            NodeContent::Extents(list) => {
                for (i, e) in list.iter().enumerate() {
                    self.data(
                        e.physical,
                        u64::from(e.length),
                        Parent::Extent(p.block, 96 + i * 32),
                    );
                }
            }
            NodeContent::ExtentTree(root) => {
                self.extent_tree(dev, *root, Parent::Pointer(p.block, 96))
            }
            NodeContent::Directory(Some(root)) => {
                self.dir_tree(dev, *root, Parent::Pointer(p.block, 96))
            }
            NodeContent::Directory(None) => {}
        }
    }

    fn data(&mut self, physical: u64, len: u64, parent: Parent) {
        self.items.insert(
            physical,
            Item {
                block: physical,
                len,
                kind: ItemKind::Data,
                parent,
            },
        );
    }

    fn extent_tree(&mut self, dev: &MemDevice, root: Pointer, parent: Parent) {
        let mut stack = vec![(root, parent)];
        while let Some((p, parent)) = stack.pop() {
            self.add(&p, ItemKind::ExtentTree, parent);
            let (_, n) = ExtentNode::decode(&block(dev, p.block)).expect("arbre sain");
            match n {
                ExtentNode::Inner(list) => {
                    for (i, (_, c)) in list.iter().enumerate() {
                        stack.push((*c, Parent::Pointer(p.block, 32 + i * 40 + 8)));
                    }
                }
                ExtentNode::Leaf(list) => {
                    for (i, e) in list.iter().enumerate() {
                        self.data(
                            e.physical,
                            u64::from(e.length),
                            Parent::Extent(p.block, 32 + i * 32),
                        );
                    }
                }
            }
        }
    }

    fn dir_tree(&mut self, dev: &MemDevice, root: Pointer, parent: Parent) {
        let mut stack = vec![(root, parent)];
        while let Some((p, parent)) = stack.pop() {
            self.add(&p, ItemKind::DirTree, parent);
            let (_, n) = DirNode::decode(&block(dev, p.block)).expect("dossier sain");
            if let DirNode::Inner(list) = n {
                let mut off = 32;
                for (name, c) in &list {
                    let ptr_at = off + 1 + name.len();
                    stack.push((*c, Parent::Pointer(p.block, ptr_at)));
                    off = ptr_at + 32;
                }
            }
        }
    }

    /// Élément qui contient le bloc `b`.
    #[must_use]
    pub fn item_at(&self, b: u64) -> Option<Item> {
        self.items
            .range(..=b)
            .next_back()
            .map(|(_, it)| *it)
            .filter(|it| b < it.block + it.len)
    }

    /// Recalcule la somme du bloc (ou de l'étendue) qui contient `b`, puis
    /// celles de ses parents, jusqu'aux superblocs.
    pub fn refresh(&self, dev: &mut MemDevice, b: u64) {
        let mut cur = b;
        // La chaîne des parents est finie (image saine) ; garde-fou.
        for _ in 0..64 {
            if self.superblocks.contains(&cur) {
                resum_superblock(dev, cur);
                return;
            }
            let Some(it) = self.item_at(cur) else {
                return;
            };
            let mut data = Vec::with_capacity(it.len as usize * BLOCK_SIZE);
            for i in 0..it.len {
                data.extend_from_slice(&block(dev, it.block + i));
            }
            let sum = u64::from(crc32c(&data)).to_le_bytes();
            match it.parent {
                Parent::Superblock(off) => {
                    for &s in &self.superblocks {
                        if let Some(sb) = dev.block_mut(s) {
                            sb[off + 16..off + 24].copy_from_slice(&sum);
                        }
                        resum_superblock(dev, s);
                    }
                    return;
                }
                Parent::Pointer(pb, off) => {
                    if let Some(pblk) = dev.block_mut(pb) {
                        pblk[off + 16..off + 24].copy_from_slice(&sum);
                    }
                    cur = pb;
                }
                Parent::Extent(pb, off) => {
                    if let Some(pblk) = dev.block_mut(pb) {
                        pblk[off + 24..off + 32].copy_from_slice(&sum);
                    }
                    cur = pb;
                }
            }
        }
    }
}

/// Recalcule la somme d'un superbloc en place.
pub fn resum_superblock(dev: &mut MemDevice, at: u64) {
    if let Some(b) = dev.block_mut(at) {
        let sum = crc32c(&b[..4088]);
        b[4088..].copy_from_slice(&u64::from(sum).to_le_bytes());
    }
}

/// Nombre de blocs d'un `MemDevice` (raccourci).
pub trait BlockCount {
    /// Nombre de blocs.
    fn block_count_u64(&self) -> u64;
}

impl BlockCount for MemDevice {
    fn block_count_u64(&self) -> u64 {
        ardoise_core::BlockDevice::block_count(self)
    }
}
