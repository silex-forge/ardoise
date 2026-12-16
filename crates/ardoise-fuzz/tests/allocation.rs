//! Une image hostile ne pilote jamais une allocation par un champ annoncé
//! (longueur, nombre d'entrées, taille, profondeur) : prouvé par un
//! allocateur qui compte, fil par fil, le pic d'octets alloués.
//!
//! Lève `unsafe_code` (comme `ardoise-sim/tests/relecture2.rs`, qui compte
//! de même) : un `GlobalAlloc` est un trait `unsafe` ; il délègue à
//! l'allocateur du système sans rien d'autre.
#![allow(
    unsafe_code,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::cell::Cell;

use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    BLOCK_SIZE, Block, BlockKind, DirNode, ExtentNode, NodeHeader, ObjectNode, Superblock,
};
use ardoise_fuzz::layout::{BlockCount, ItemKind, Layout};
use ardoise_fuzz::rng::{Rng, RngExt};
use ardoise_fuzz::targets::{inspect, sample_image};

struct Counting;

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        let _ = CURRENT.try_with(|c| {
            let now = c.get() + layout.size();
            c.set(now);
            let _ = PEAK.try_with(|p| p.set(p.get().max(now)));
        });
        // SAFETY : délégation pure à l'allocateur du système.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        let _ = CURRENT.try_with(|c| c.set(c.get().saturating_sub(layout.size())));
        // SAFETY : délégation pure à l'allocateur du système.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Pic d'octets alloués par `f` sur ce fil, au-delà de l'état de départ.
fn peak<R>(f: impl FnOnce() -> R) -> usize {
    let base = CURRENT.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let r = f();
    drop(r);
    PEAK.with(Cell::get).saturating_sub(base)
}

/// Plus grand pic toléré pour décoder un bloc : un nœud de dossier plein
/// (≈ 370 entrées et leurs noms) tient bien en dessous.
const BLOCK_DECODE_BOUND: usize = 64 * 1024;

fn header(kind: BlockKind, level: u8, count: u32) -> Block {
    let mut b = [0u8; BLOCK_SIZE];
    NodeHeader {
        kind,
        level,
        count,
        object: 20,
        generation: 1,
    }
    .write(&mut b)
    .unwrap();
    b
}

#[test]
fn object_node_counts_and_sizes_do_not_drive_allocation() {
    for storage in 0u8..=3 {
        for count in [0, 96, 97, u32::MAX] {
            for size in [0u64, 3072, 3073, u64::MAX] {
                let mut b = header(BlockKind::ObjectNode, 0, count);
                b[32] = 1;
                b[33] = storage;
                b[40..48].copy_from_slice(&size.to_le_bytes());
                b[56..64].copy_from_slice(&1u64.to_le_bytes());
                b[64..72].copy_from_slice(&2u64.to_le_bytes());
                b[72..80].copy_from_slice(&1u64.to_le_bytes());
                // Charge pleine d'étendues plausibles.
                for i in 0..96 {
                    let at = 96 + 32 * i;
                    b[at..at + 4].copy_from_slice(&(i as u32).to_le_bytes());
                    b[at + 4..at + 6].copy_from_slice(&1u16.to_le_bytes());
                }
                let p = peak(|| ObjectNode::decode(&b));
                assert!(
                    p <= BLOCK_DECODE_BOUND,
                    "rangement {storage}, {count}, {size} : {p} octets"
                );
            }
        }
    }
}

#[test]
fn tree_node_counts_and_name_lengths_do_not_drive_allocation() {
    for level in [0u8, 1, 7, 8, 255] {
        for count in [1u32, 127, 128, 369, 370, u32::MAX] {
            // Dossier : longueurs de 65 535 octets annoncées partout.
            let mut b = header(BlockKind::DirTree, level, count);
            for x in b[32..].iter_mut() {
                *x = 0xFF;
            }
            let p = peak(|| DirNode::decode(&b));
            assert!(
                p <= BLOCK_DECODE_BOUND,
                "dossier {level}/{count} : {p} octets"
            );
            // Nom de longueur 1 répété : le plus d'entrées possible.
            let mut b = header(BlockKind::DirTree, level, count);
            let mut at = 32;
            while at + 12 <= BLOCK_SIZE {
                b[at..at + 8].copy_from_slice(&16u64.to_le_bytes());
                b[at + 8] = 1;
                b[at + 9] = 1;
                b[at + 11] = b'a';
                at += 12;
            }
            let p = peak(|| DirNode::decode(&b));
            assert!(
                p <= BLOCK_DECODE_BOUND,
                "dossier serré {level}/{count} : {p} octets"
            );
            let b = header(BlockKind::ExtentTree, level, count);
            let p = peak(|| ExtentNode::decode(&b));
            assert!(
                p <= BLOCK_DECODE_BOUND,
                "étendues {level}/{count} : {p} octets"
            );
        }
    }
}

#[test]
fn superblock_decoding_does_not_allocate() {
    let mut rng = Rng::new(5);
    for _ in 0..200 {
        let mut b = [0u8; BLOCK_SIZE];
        b.copy_from_slice(&rng.bytes(BLOCK_SIZE));
        b[..8].copy_from_slice(b"ARDOISE\0");
        let sum = crc32c(&b[..4088]);
        b[4088..].copy_from_slice(&u64::from(sum).to_le_bytes());
        let p = peak(|| Superblock::decode(&b, 1, u64::MAX));
        assert_eq!(p, 0);
    }
}

/// Images mutées (champs annoncés compris, sommes recalculées) : le pic
/// d'allocation de tout ce que fait l'outil (montage, vérification
/// complète, lecture de chaque chemin) est borné par la taille **réelle**
/// de l'image, jamais par une valeur lue.
#[test]
fn hostile_images_allocate_in_proportion_to_their_real_size() {
    let cases = if cfg!(miri) { 2 } else { 300 };
    let mut rng = Rng::new(0xA110C);
    let mut worst = 0f64;
    for _ in 0..cases {
        let seed = rng.next_u64();
        let mut r = Rng::new(seed);
        let (tree, mut dev) = sample_image(&mut r, 30, false);
        let layout = Layout::of(&dev);
        // Valeurs extrêmes dans les champs qui annoncent une quantité.
        let keys: Vec<u64> = layout.items.keys().copied().collect();
        let it = layout.items[&r.pick(&keys)];
        let b = dev.block_mut(it.block).unwrap();
        let (off, w) = match it.kind {
            ItemKind::ObjectNode | ItemKind::DomainNode => {
                r.pick(&[(4usize, 4usize), (40, 8), (72, 8)])
            }
            ItemKind::DirTree | ItemKind::ExtentTree => r.pick(&[(4, 4), (1, 1)]),
            ItemKind::ObjectTable | ItemKind::SpaceMap => (25, 1),
            _ => (0, 1),
        };
        for x in b[off..off + w].iter_mut() {
            *x = 0xFF;
        }
        layout.refresh(&mut dev, it.block);
        let bytes = dev.block_count_u64() as usize * BLOCK_SIZE;
        let p = peak(|| inspect(&dev, &tree));
        // Tampons de lecture de l'outil (256 Kio) et structures du parcours.
        let bound = 4 * bytes + (1 << 20);
        assert!(
            p <= bound,
            "graine {seed} : {p} octets pour une image de {bytes}"
        );
        worst = worst.max(p as f64 / bytes as f64);
    }
    eprintln!("pic d'allocation au pire : {worst:.2} × la taille de l'image");
}
