//! Mutations ciblées : un champ d'une structure d'une image saine reçoit une
//! valeur limite, un bit inversé ou une valeur au hasard ; puis, le plus
//! souvent, les sommes sont recalculées jusqu'au superbloc.

use ardoise_core::MemDevice;
use ardoise_format::{
    BLOCK_SIZE, DOMAIN_SIZE, DirNode, ExtentNode, HEADER_SIZE, NodeContent, ObjectNode,
    RADIX_FANOUT, dir_inner_entry_size, dir_leaf_entry_size, radix_entry,
};

use crate::layout::{BlockCount, ItemKind, Layout, Parent, resum_superblock};
use crate::rng::{Rng, RngExt};

/// Champ d'une structure : nom, octet de début dans le bloc, largeur, et
/// « strict » : tout changement **doit** être détecté.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// Nom, pour la couverture (`structure.champ`).
    pub name: &'static str,
    /// Octet de début dans le bloc.
    pub off: usize,
    /// Largeur en octets.
    pub width: usize,
    /// Tout changement doit être détecté.
    pub strict: bool,
}

const fn f(name: &'static str, off: usize, width: usize, strict: bool) -> Field {
    Field {
        name,
        off,
        width,
        strict,
    }
}

/// Mutation appliquée.
#[derive(Clone, Copy, Debug)]
pub struct Mutation {
    /// Bloc muté.
    pub block: u64,
    /// Champ muté.
    pub field: Field,
    /// Sommes recalculées.
    pub fixup: bool,
    /// Les octets ont vraiment changé.
    pub changed: bool,
}

fn pointer_fields(prefix: &'static [&'static str; 7], base: usize, out: &mut Vec<Field>) {
    out.extend([
        f(prefix[0], base, 8, false),
        f(prefix[1], base + 8, 8, false),
        f(prefix[2], base + 16, 4, true),
        f(prefix[3], base + 20, 4, true),
        f(prefix[4], base + 24, 1, true),
        f(prefix[5], base + 25, 1, true),
        f(prefix[6], base + 26, 6, true),
    ]);
}

macro_rules! ptr_names {
    ($p:literal) => {
        &[
            concat!($p, ".block"),
            concat!($p, ".birth"),
            concat!($p, ".sum"),
            concat!($p, ".sum_high"),
            concat!($p, ".kind"),
            concat!($p, ".level"),
            concat!($p, ".reserved"),
        ]
    };
}

fn extent_fields(prefix: &'static [&'static str; 7], base: usize, out: &mut Vec<Field>) {
    out.extend([
        f(prefix[0], base, 4, false),
        f(prefix[1], base + 4, 2, true),
        f(prefix[2], base + 6, 2, true),
        f(prefix[3], base + 8, 8, false),
        f(prefix[4], base + 16, 8, false),
        f(prefix[5], base + 24, 4, true),
        f(prefix[6], base + 28, 4, true),
    ]);
}

/// Taille d'une étendue d'une liste : 72 octets scellée (0.19.0).
fn ext_stride(list: &[ardoise_format::Extent]) -> usize {
    if list.first().is_some_and(|e| e.seal.is_some()) {
        ardoise_format::SEALED_EXTENT_SIZE
    } else {
        32
    }
}

/// Le nonce et l'étiquette d'une étendue scellée : la clé les refuse.
fn seal_fields(
    prefix: &'static str,
    base: usize,
    stride: usize,
    rng: &mut Rng,
    out: &mut Vec<Field>,
) {
    if stride > 32 {
        out.push(f(prefix, base + 32 + rng.index(stride - 32), 1, true));
    }
}

macro_rules! ext_names {
    ($p:literal) => {
        &[
            concat!($p, ".logical"),
            concat!($p, ".length"),
            concat!($p, ".flags"),
            concat!($p, ".physical"),
            concat!($p, ".birth"),
            concat!($p, ".sum"),
            concat!($p, ".sum_high"),
        ]
    };
}

fn header_fields(p: &'static [&'static str; 7], out: &mut Vec<Field>) {
    out.extend([
        f(p[0], 0, 1, true),
        f(p[1], 1, 1, true),
        f(p[2], 2, 2, true),
        f(p[3], 4, 4, true),
        f(p[4], 8, 8, true),
        f(p[5], 16, 8, true),
        f(p[6], 24, 8, true),
    ]);
}

macro_rules! hdr_names {
    ($p:literal) => {
        &[
            concat!($p, ".header.kind"),
            concat!($p, ".header.level"),
            concat!($p, ".header.reserved"),
            concat!($p, ".header.count"),
            concat!($p, ".header.object"),
            concat!($p, ".header.generation"),
            concat!($p, ".header.reserved2"),
        ]
    };
}

/// Champs du superbloc.
#[must_use]
pub fn superblock_fields(rng: &mut Rng) -> Vec<Field> {
    let mut v = vec![
        f("superblock.magic", 0, 8, true),
        f("superblock.version", 8, 2, true),
        f("superblock.algorithm", 10, 1, true),
        f("superblock.slot", 11, 1, true),
        f("superblock.copy", 12, 1, true),
        f("superblock.copies", 13, 1, true),
        f("superblock.reserved", 14, 2, true),
        f("superblock.block_size", 16, 4, true),
        f("superblock.incompat", 20, 4, true),
        // Lecture seule compatible et compatible : inconnues, elles laissent
        // monter (en lecture seule pour la première).
        f("superblock.ro_compat", 24, 4, false),
        f("superblock.compat", 28, 4, false),
        f("superblock.total_blocks", 32, 8, true),
        f("superblock.generation", 40, 8, false),
        f("superblock.uuid", 48, 16, false),
        f("superblock.next_object", 128, 8, false),
        f("superblock.commit_time", 136, 8, false),
        f("superblock.reserved_blocks", 144, 8, false),
        f("superblock.used_blocks", 152, 8, true),
        f("superblock.tail", 160 + 8 * rng.index(491), 8, true),
        f("superblock.checksum", 4088, 8, false),
    ];
    pointer_fields(ptr_names!("superblock.object_table"), 64, &mut v);
    pointer_fields(ptr_names!("superblock.space_map"), 96, &mut v);
    v
}

/// Champs d'un élément de l'image, selon son genre et son contenu.
#[must_use]
pub fn item_fields(rng: &mut Rng, kind: ItemKind, b: &[u8; BLOCK_SIZE], len: u64) -> Vec<Field> {
    let mut v = Vec::new();
    match kind {
        ItemKind::ObjectTable | ItemKind::SpaceMap => {
            if rng.one_in(4) {
                if kind == ItemKind::ObjectTable {
                    header_fields(hdr_names!("object_table"), &mut v);
                } else {
                    header_fields(hdr_names!("space_map"), &mut v);
                }
                return v;
            }
            let used: Vec<usize> = (0..RADIX_FANOUT)
                .filter(|&i| matches!(radix_entry(b, i), Ok(Some(_))))
                .map(|i| i as usize)
                .collect();
            if !used.is_empty() && !rng.one_in(4) {
                let base = HEADER_SIZE + rng.pick(&used) * 32;
                if kind == ItemKind::ObjectTable {
                    pointer_fields(ptr_names!("object_table.entry"), base, &mut v);
                } else {
                    pointer_fields(ptr_names!("space_map.entry"), base, &mut v);
                }
            } else {
                let name = if kind == ItemKind::ObjectTable {
                    "object_table.null_entry"
                } else {
                    "space_map.null_entry"
                };
                let free: Vec<usize> = (0..RADIX_FANOUT as usize)
                    .filter(|i| !used.contains(i))
                    .collect();
                if let Some(&i) = free.get(rng.index(free.len().max(1))) {
                    v.push(f(name, HEADER_SIZE + i * 32 + rng.index(32), 1, true));
                }
            }
        }
        ItemKind::Bitmap => {
            if rng.one_in(4) {
                header_fields(hdr_names!("bitmap"), &mut v);
            } else {
                v.push(f(
                    "bitmap.byte",
                    HEADER_SIZE + rng.index(BLOCK_SIZE - HEADER_SIZE),
                    1,
                    true,
                ));
            }
        }
        ItemKind::Data => {
            let off = rng.index((len as usize * BLOCK_SIZE).min(BLOCK_SIZE));
            v.push(f("data.byte", off, 1, false));
        }
        ItemKind::ObjectNode | ItemKind::DomainNode => {
            header_fields(hdr_names!("node"), &mut v);
            v.extend([
                f("node.kind", 32, 1, true),
                f("node.storage", 33, 1, true),
                f("node.flags", 34, 2, true),
                f("node.domain", 36, 4, true),
                f("node.size", 40, 8, false),
                f("node.created", 48, 8, false),
                f("node.modified", 56, 8, false),
                f("node.parent", 64, 8, true),
                f("node.blocks", 72, 8, true),
                f("node.reserved", 80 + 8 * rng.index(2), 8, true),
                f("node.tail", 3168 + 8 * rng.index(116), 8, true),
            ]);
            if let Ok(n) = ObjectNode::decode(b) {
                match &n.content {
                    NodeContent::Inline(d) if kind == ItemKind::DomainNode => {
                        let base = 96 + DOMAIN_SIZE * rng.index(d.len() / DOMAIN_SIZE);
                        v.extend([
                            f("domain.limit", base, 8, false),
                            f("domain.usage", base + 8, 8, true),
                            f("domain.user", base + 16, 8, false),
                            f("domain.application", base + 24, 8, false),
                            f("domain.kind", base + 32, 1, false),
                            f("domain.cipher", base + 33, 1, true),
                            f("domain.reserved", base + 34, 2, true),
                            f("domain.key_version", base + 36, 4, true),
                            // Plafond d'objets : sans effet tant qu'il
                            // reste au-dessus du compte.
                            f("domain.objects_limit", base + 40, 8, false),
                            f("domain.objects", base + 48, 8, true),
                            f("domain.tail", base + 56 + 8 * rng.index(9), 8, true),
                        ]);
                    }
                    NodeContent::Inline(d) => {
                        if d.is_empty() {
                            v.push(f("node.inline_tail", 96 + rng.index(3072), 1, true));
                        } else {
                            v.push(f("node.inline", 96 + rng.index(d.len()), 1, false));
                        }
                    }
                    NodeContent::Extents(list) => {
                        if list.is_empty() {
                            v.push(f("node.extents_tail", 96 + rng.index(3072), 1, true));
                        } else {
                            let stride = ext_stride(list);
                            let base = 96 + stride * rng.index(list.len());
                            extent_fields(ext_names!("node.extent"), base, &mut v);
                            seal_fields("node.extent.seal", base, stride, rng, &mut v);
                        }
                    }
                    NodeContent::ExtentTree(_) => {
                        pointer_fields(ptr_names!("node.extent_root"), 96, &mut v);
                    }
                    NodeContent::Directory(Some(_)) => {
                        pointer_fields(ptr_names!("node.dir_root"), 96, &mut v);
                    }
                    NodeContent::Directory(None) => {
                        v.push(f("node.dir_null_root", 96 + rng.index(32), 1, true));
                    }
                }
            }
        }
        ItemKind::ExtentTree => {
            header_fields(hdr_names!("extent_tree"), &mut v);
            match ExtentNode::decode(b) {
                Ok((_, ExtentNode::Leaf(list))) => {
                    let stride = ext_stride(&list);
                    let base = 32 + stride * rng.index(list.len());
                    extent_fields(ext_names!("extent_tree.leaf"), base, &mut v);
                    seal_fields("extent_tree.leaf.seal", base, stride, rng, &mut v);
                }
                Ok((_, ExtentNode::Inner(list))) => {
                    let base = 32 + 40 * rng.index(list.len());
                    v.push(f("extent_tree.inner.key", base, 4, false));
                    v.push(f("extent_tree.inner.reserved", base + 4, 4, true));
                    pointer_fields(ptr_names!("extent_tree.inner.child"), base + 8, &mut v);
                }
                Err(_) => {}
            }
        }
        ItemKind::DirTree => {
            header_fields(hdr_names!("dir_tree"), &mut v);
            match DirNode::decode(b) {
                Ok((_, DirNode::Leaf(list))) => {
                    let k = rng.index(list.len());
                    let base = 32
                        + list[..k]
                            .iter()
                            .map(|e| dir_leaf_entry_size(e.name.len()))
                            .sum::<usize>();
                    let nlen = list[k].name.len();
                    v.extend([
                        f("dir_tree.leaf.object", base, 8, true),
                        f("dir_tree.leaf.kind", base + 8, 1, true),
                        f("dir_tree.leaf.name_len", base + 9, 2, false),
                        f("dir_tree.leaf.name", base + 11 + rng.index(nlen), 1, false),
                    ]);
                }
                Ok((_, DirNode::Inner(list))) => {
                    let k = rng.index(list.len());
                    let base = 32
                        + list[..k]
                            .iter()
                            .map(|(n, _)| dir_inner_entry_size(n.len()))
                            .sum::<usize>();
                    let nlen = list[k].0.len();
                    v.push(f("dir_tree.inner.name_len", base, 2, false));
                    v.push(f(
                        "dir_tree.inner.name",
                        base + 2 + rng.index(nlen),
                        1,
                        false,
                    ));
                    pointer_fields(ptr_names!("dir_tree.inner.child"), base + 2 + nlen, &mut v);
                }
                Err(_) => {}
            }
        }
    }
    v
}

/// Valeur de mutation pour un champ de `width` octets.
fn value(rng: &mut Rng, old: &[u8], total: u64, next_object: u64) -> Vec<u8> {
    let w = old.len();
    let mut cur = [0u8; 16];
    cur[..w.min(16)].copy_from_slice(&old[..w.min(16)]);
    let oldv = u64::from_le_bytes(cur[..8].try_into().unwrap_or([0; 8]));
    let max = if w >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * w)) - 1
    };
    let v: u64 = match rng.below(16) {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => max,
        4 => max - 1,
        5 => oldv.wrapping_add(1) & max,
        6 => oldv.wrapping_sub(1) & max,
        7 => oldv ^ (1u64 << rng.below((8 * w.min(8)) as u64)),
        8 => total & max,
        9 => total.wrapping_sub(1) & max,
        10 => total.wrapping_sub(2) & max,
        11 => rng.below(total) & max,
        12 => next_object & max,
        13 => 16 + rng.below(8),
        14 => 3 + rng.below(6),
        _ => rng.next_u64() & max,
    };
    let mut out = v.to_le_bytes().to_vec();
    out.resize(w, 0);
    if w > 8 {
        // Champs larges (UUID, réservés) : octets au hasard.
        out = rng.bytes(w);
    }
    out
}

/// Mutation **structurelle** (relecture n° 1, I7) : le pointeur (ou
/// l'étendue, bloc logique gardé) d'un élément est remplacé par celui d'un
/// autre, sommes recalculées jusqu'au superbloc. Engendre partages, DAG,
/// pointeurs croisés et remontants, cycles apparents. Toujours stricte :
/// l'ancien sous-arbre n'est plus atteint mais reste marqué dans la carte,
/// le nouveau l'est deux fois — une image saine n'en sort jamais.
fn graft(rng: &mut Rng, dev: &mut MemDevice, layout: &Layout) -> Option<Mutation> {
    let slots: Vec<(u64, usize, bool)> = layout
        .items
        .values()
        .filter_map(|it| match it.parent {
            Parent::Pointer(b, off) => Some((b, off, false)),
            Parent::Extent(b, off) => Some((b, off, true)),
            Parent::Superblock(_) => None,
        })
        .collect();
    if slots.len() < 2 {
        return None;
    }
    let (to_block, to_off, to_extent) = rng.pick(&slots);
    let (from_block, from_off, from_extent) = rng.pick(&slots);
    let src = *dev.block(from_block)?;
    // Une étendue garde son bloc logique (l'ordre du fichier reste juste) ;
    // un pointeur reçoit un pointeur, une étendue une étendue.
    let (start, name) = match (to_extent, from_extent) {
        (false, false) => (0, "graft.pointer"),
        (true, true) => (4, "graft.extent"),
        _ => return None,
    };
    let piece = src.get(from_off + start..from_off + 32)?.to_vec();
    let dst = dev.block_mut(to_block)?;
    let old = dst.get(to_off + start..to_off + 32)?.to_vec();
    dst.get_mut(to_off + start..to_off + 32)?
        .copy_from_slice(&piece);
    layout.refresh(dev, to_block);
    Some(Mutation {
        block: to_block,
        field: f(name, to_off + start, 32 - start, true),
        fixup: true,
        changed: piece != old,
    })
}

/// Applique une mutation ciblée à une image saine dont `layout` est la
/// carte.
pub fn mutate(rng: &mut Rng, dev: &mut MemDevice, layout: &Layout, next_object: u64) -> Mutation {
    if rng.one_in(10)
        && let Some(m) = graft(rng, dev, layout)
    {
        return m;
    }
    let total = dev.block_count_u64();
    let on_sb = rng.one_in(8) || layout.items.is_empty();
    let (block, fields) = if on_sb {
        let at = rng.pick(&layout.superblocks);
        (at, superblock_fields(rng))
    } else {
        // Genre d'abord (uniforme parmi les genres présents), élément
        // ensuite : les nœuds internes, rares, sont mutés aussi souvent que
        // les autres.
        let mut kinds: Vec<ItemKind> = layout.items.values().map(|it| it.kind).collect();
        kinds.sort();
        kinds.dedup();
        let kind = rng.pick(&kinds);
        let mut keys: Vec<u64> = layout
            .items
            .values()
            .filter(|it| it.kind == kind)
            .map(|it| it.block)
            .collect();
        if kind == ItemKind::ExtentTree || kind == ItemKind::DirTree {
            // Une fois sur deux, un nœud interne s'il y en a.
            let inner: Vec<u64> = keys
                .iter()
                .copied()
                .filter(|&b| dev.block(b).is_some_and(|blk| blk[1] > 0))
                .collect();
            if !inner.is_empty() && rng.one_in(2) {
                keys = inner;
            }
        }
        let it = layout.items[&rng.pick(&keys)];
        let blk = it.block + rng.below(it.len);
        let b = *dev.block(blk).unwrap_or(&[0; BLOCK_SIZE]);
        (blk, item_fields(rng, it.kind, &b, 1))
    };
    let field = if fields.is_empty() {
        f("data.byte", rng.index(BLOCK_SIZE), 1, false)
    } else {
        rng.pick(&fields)
    };
    let fixup = !rng.one_in(8);
    let mut changed = false;
    let mut field = field;
    if let Some(b) = dev.block_mut(block) {
        let old = b[field.off..field.off + field.width].to_vec();
        let new = value(rng, &old, total, next_object);
        changed = new != old;
        // Le drapeau des dates (bit 1, 0.20.0) seul : un nœud daté devenu
        // nœud d'avant (dates inconnues), ou l'inverse, est un nœud valide
        // sur un volume qui a la fonction. Indétectable par construction.
        if field.name == "node.flags" && dated_flip_only(&old, &new) {
            field.strict = false;
        }
        b[field.off..field.off + field.width].copy_from_slice(&new);
    }
    if fixup {
        if on_sb {
            resum_superblock(dev, block);
        } else {
            layout.refresh(dev, block);
        }
    }
    Mutation {
        block,
        field,
        fixup,
        changed,
    }
}

/// `old` et `new` (drapeaux d'un nœud) ne diffèrent que du bit 1.
fn dated_flip_only(old: &[u8], new: &[u8]) -> bool {
    let word = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    old.len() == 2 && new.len() == 2 && word(old) ^ word(new) == 2
}
