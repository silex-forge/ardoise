//! Carte d'espace de la construction aux frontières des feuilles (relecture
//! n° 1, C2) : pour toute taille, `mkfs` → `check` passe et les quatre
//! superblocs sont marqués occupés.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use std::collections::BTreeMap;

use ardoise_core::*;
use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, MAX_VOLUME_BLOCKS, bitmap_get, positions,
    radix_digit, radix_entry,
};
use common::*;

/// Volume creux : seuls les blocs écrits occupent la mémoire.
#[derive(Default)]
struct Sparse {
    blocks: u64,
    data: BTreeMap<u64, Block>,
}

impl BlockDevice for Sparse {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_block(&self, i: u64, b: &mut Block) -> Result<(), IoError> {
        if i >= self.blocks {
            return Err(IoError);
        }
        *b = self.data.get(&i).copied().unwrap_or([0; BLOCK_SIZE]);
        Ok(())
    }
}

impl BlockDeviceMut for Sparse {
    fn write_block(&mut self, i: u64, b: &Block) -> Result<(), IoError> {
        if i >= self.blocks {
            return Err(IoError);
        }
        self.data.insert(i, *b);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

/// Bit de la carte d'espace montée pour le bloc `blk`.
fn allocated<D: BlockDevice>(fs: &Filesystem<D>, blk: u64) -> bool {
    let sb = fs.superblock();
    let mut ptr = sb.space_map;
    let mut level = ptr.level;
    let leaf = blk / BITMAP_BITS;
    loop {
        let mut b = [0u8; BLOCK_SIZE];
        fs.device().read_block(ptr.block, &mut b).unwrap();
        match radix_entry(&b, radix_digit(leaf, level)).unwrap() {
            None => return false,
            Some(child) if level == 0 => {
                assert_eq!(child.kind, BlockKind::Bitmap);
                fs.device().read_block(child.block, &mut b).unwrap();
                return bitmap_get(&b, blk % BITMAP_BITS);
            }
            Some(child) => {
                ptr = child;
                level -= 1;
            }
        }
    }
}

#[test]
fn every_size_around_leaf_boundaries_builds_a_sane_volume() {
    let mut sizes = vec![64u64, 65, 66];
    // Les plus grands volumes (2⁴⁰ blocs) dépassent sous Miri le plafond de
    // durée ; leurs bords sont vérifiés hors de Miri.
    if !cfg!(miri) {
        sizes.extend([
            MAX_VOLUME_BLOCKS - 2,
            MAX_VOLUME_BLOCKS - 1,
            MAX_VOLUME_BLOCKS,
        ]);
    }
    let multiples: &[u64] = if cfg!(miri) {
        &[1]
    } else {
        &[1, 2, 3, 127, 128, 129, 1 << 20]
    };
    for &k in multiples {
        // Sous Miri, les seuls voisins immédiats de chaque bord (le test
        // complet dépasse le plafond de durée sur une machine chargée).
        let around: &[i64] = if cfg!(miri) {
            &[-1, 0, 1]
        } else {
            &[-2, -1, 0, 1, 2]
        };
        for &d in around {
            sizes.push((k * BITMAP_BITS).checked_add_signed(d).unwrap());
        }
    }
    for n in sizes {
        let mut dev = Sparse {
            blocks: n,
            ..Sparse::default()
        };
        build(&mut dev, &tree(&[("f", b"x")]), &options(n)).unwrap();
        let fs = Filesystem::mount(&dev).unwrap();
        let r = check(&fs, &CheckLimits::default());
        assert!(r.errors.is_empty(), "N = {n} : {:?}", r.errors);
        for p in positions(n) {
            assert!(allocated(&fs, p), "N = {n} : superbloc {p} libre");
        }
    }
}
