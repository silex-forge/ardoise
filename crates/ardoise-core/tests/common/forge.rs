//! Falsification hors ligne d'une image (audit du 2026-12-24) : ce que
//! ferait quelqu'un qui écrit le disque éteint puis le rend. Un nœud ou une
//! feuille de dossier est réécrit, puis toutes les sommes CRC32C sont
//! recalculées jusqu'aux deux copies du superbloc de la génération montée :
//! aucune n'est liée à une clé, le volume se monte sans rien remarquer.
//!
//! Partagé par les essais de `ardoise-core` et, par `#[path]`, par ceux de
//! `ardoise-serve`.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::arithmetic_side_effects
)]

use ardoise_core::{BlockDevice, MemDevice};
use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    Block, DOMAIN_SIZE, DirEntry, DirNode, Domain, HEADER_SIZE, KeyTable, NodeContent, OBJ_DOMAINS,
    OBJ_KEYS, ObjectNode, POINTER_SIZE, Pointer, Superblock, position, radix_digit, radix_entry,
};

/// Le superbloc que le montage retiendra (la plus haute génération des
/// primaires).
pub fn superblock(dev: &MemDevice) -> Superblock {
    let n = dev.block_count();
    [0u64, 1]
        .into_iter()
        .filter_map(|p| Superblock::decode(dev.block(p)?, p, n).ok())
        .max_by_key(|s| s.generation)
        .expect("un primaire valide")
}

/// Chemin de la table des objets jusqu'à l'entrée de `id` : chaque bloc de
/// radix et l'octet où commence l'entrée suivie ; puis le pointeur du nœud.
fn path(dev: &MemDevice, sb: &Superblock, id: u64) -> (Vec<(u64, usize)>, Pointer) {
    let mut out = Vec::new();
    let mut ptr = sb.object_table;
    loop {
        let b = dev.block(ptr.block).unwrap();
        let digit = radix_digit(id, ptr.level);
        let child = radix_entry(b, digit).unwrap().expect("objet présent");
        out.push((ptr.block, HEADER_SIZE + POINTER_SIZE * digit as usize));
        if ptr.level == 0 {
            return (out, child);
        }
        ptr = child;
    }
}

/// Le nœud de l'objet `id`, tel qu'il est sur le disque.
pub fn node(dev: &MemDevice, id: u64) -> ObjectNode {
    let (_, ptr) = path(dev, &superblock(dev), id);
    ObjectNode::decode(dev.block(ptr.block).unwrap()).unwrap()
}

/// Remplace sur place le bloc du nœud de `id` par `block`, et recalcule les
/// sommes de la table des objets et des deux copies du superbloc.
fn put_node(dev: &mut MemDevice, id: u64, block: &Block) {
    let mut sb = superblock(dev);
    let (path, ptr) = path(dev, &sb, id);
    *dev.block_mut(ptr.block).unwrap() = *block;
    let mut child = Pointer {
        checksum: crc32c(block),
        ..ptr
    };
    for i in (0..path.len()).rev() {
        let (at, offset) = path[i];
        let b = dev.block_mut(at).unwrap();
        b[offset..offset + POINTER_SIZE].copy_from_slice(&Pointer::encode(Some(&child)));
        let checksum = crc32c(b);
        // Le pointeur de ce bloc est dans son parent (le superbloc pour la
        // racine) : seule sa somme change.
        let own = match i.checked_sub(1) {
            None => sb.object_table,
            Some(up) => {
                let (up, up_offset) = path[up];
                let bytes: [u8; POINTER_SIZE] = dev.block(up).unwrap()
                    [up_offset..up_offset + POINTER_SIZE]
                    .try_into()
                    .unwrap();
                Pointer::decode(&bytes).unwrap().unwrap()
            }
        };
        child = Pointer { checksum, ..own };
    }
    sb.object_table = child;
    let n = dev.block_count();
    for mirror in [false, true] {
        let copy = Superblock { mirror, ..sb };
        let at = position(n.min(sb.total_blocks), sb.slot(), mirror);
        *dev.block_mut(at).unwrap() = copy.encode().unwrap();
    }
}

/// Réécrit le nœud de l'objet `id` par `edit` (le nœud forgé doit rester
/// valide en lui-même : c'est ce qu'un attaquant soigneux écrirait).
pub fn forge_node(dev: &mut MemDevice, id: u64, edit: impl FnOnce(&mut ObjectNode)) {
    let mut n = node(dev, id);
    edit(&mut n);
    let block = n.encode().expect("nœud forgé valide en lui-même");
    put_node(dev, id, &block);
}

/// Réécrit les entrées du dossier `dir`, dont l'arbre tient en une feuille,
/// par `edit`, puis le nœud du dossier (somme de la feuille, nombre
/// d'entrées).
pub fn forge_entries(dev: &mut MemDevice, dir: u64, edit: impl FnOnce(&mut Vec<DirEntry>)) {
    let n = node(dev, dir);
    let NodeContent::Directory(Some(root)) = n.content else {
        panic!("dossier non vide attendu");
    };
    assert_eq!(root.level, 0, "dossier d'une seule feuille attendu");
    let (header, leaf) = DirNode::decode(dev.block(root.block).unwrap()).unwrap();
    let DirNode::Leaf(mut entries) = leaf else {
        panic!("feuille attendue");
    };
    edit(&mut entries);
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let count = entries.len() as u64;
    let block = DirNode::Leaf(entries)
        .encode(dir, header.generation, 0)
        .expect("feuille forgée valide en elle-même");
    *dev.block_mut(root.block).unwrap() = block;
    let root = Pointer {
        checksum: crc32c(&block),
        ..root
    };
    forge_node(dev, dir, |n| {
        n.size = count;
        n.content = NodeContent::Directory(Some(root));
    });
}

/// Réécrit le superbloc retenu par `edit`, sommes refaites, sur ses deux
/// copies (aucune n'est liée à une clé).
pub fn forge_superblock(dev: &mut MemDevice, edit: impl FnOnce(&mut Superblock)) {
    let mut sb = superblock(dev);
    edit(&mut sb);
    let n = dev.block_count();
    for mirror in [false, true] {
        let copy = Superblock { mirror, ..sb };
        let at = position(n.min(sb.total_blocks), sb.slot(), mirror);
        *dev.block_mut(at).unwrap() = copy.encode().unwrap();
    }
}

/// La table des domaines, telle qu'elle est sur le disque (rangée en
/// ligne : peu de domaines).
pub fn domains(dev: &MemDevice) -> Vec<Domain> {
    let NodeContent::Inline(data) = node(dev, OBJ_DOMAINS).content else {
        panic!("table des domaines en ligne attendue");
    };
    data.chunks_exact(DOMAIN_SIZE)
        .map(|c| Domain::decode(c.try_into().unwrap()).unwrap())
        .collect()
}

/// Réécrit la table des domaines par `edit` (elle n'est gardée que par des
/// sommes).
pub fn forge_domains(dev: &mut MemDevice, edit: impl FnOnce(&mut Vec<Domain>)) {
    let mut list = domains(dev);
    edit(&mut list);
    let data: Vec<u8> = list.iter().flat_map(Domain::encode).collect();
    forge_node(dev, OBJ_DOMAINS, |n| {
        n.size = data.len() as u64;
        n.content = NodeContent::Inline(data);
    });
}

/// Réécrit la table des clés par `edit` (ses emplacements sont liés à la
/// clé ; la table elle-même n'est gardée que par des sommes).
pub fn forge_keys(dev: &mut MemDevice, edit: impl FnOnce(&mut KeyTable)) {
    let NodeContent::Inline(data) = node(dev, OBJ_KEYS).content else {
        panic!("table des clés en ligne attendue");
    };
    let mut table = KeyTable::decode(&data).unwrap();
    edit(&mut table);
    let data = table.encode().unwrap().to_vec();
    forge_node(dev, OBJ_KEYS, |n| n.content = NodeContent::Inline(data));
}

/// Vide le dossier `dir` comme le ferait un attaquant : plus d'entrées,
/// taille nulle, sommes refaites (ses blocs restent perdus).
pub fn forge_empty(dev: &mut MemDevice, dir: u64) {
    forge_node(dev, dir, |n| {
        n.size = 0;
        n.content = NodeContent::Directory(None);
    });
}
