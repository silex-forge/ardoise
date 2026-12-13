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
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, MAX_VOLUME_BLOCKS, OBJ_ROOT, ObjectKind, bitmap_get,
    positions, radix_digit, radix_entry,
};
use common::*;

/// Volume creux : seuls les blocs écrits occupent la mémoire.
#[derive(Clone, Default)]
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

/// Bits à 1 de la carte dans `[from, to)`.
fn count<D: BlockDevice>(fs: &Filesystem<D>, from: u64, to: u64) -> u64 {
    (from..to).filter(|b| allocated(fs, *b)).count() as u64
}

/// Monte `w` en lecture et exige un volume sain.
fn sane(w: &FsWriter<Sparse>) {
    let fs = Filesystem::mount(w.committed().device()).unwrap();
    let r = check(&fs, &CheckLimits::default());
    assert!(r.errors.is_empty() && !r.truncated, "{:?}", r.errors);
}

/// L'écriture sur trois feuilles de carte : l'allocation passe d'une
/// feuille à la suivante, une feuille naît à son premier bloc et disparaît
/// avec son dernier, et la carte reste exacte à chaque génération.
#[test]
#[cfg_attr(miri, ignore = "127 Mio écrits : hors de portée de Miri")]
fn writes_cross_map_leaves_and_an_emptied_leaf_disappears() {
    let n = 2 * BITMAP_BITS + 600;
    let mut dev = Sparse {
        blocks: n,
        ..Sparse::default()
    };
    build(&mut dev, &tree(&[("f", b"x")]), &options(n)).unwrap();
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    // La feuille du milieu est absente : rien n'y est alloué.
    assert_eq!(count(w.committed(), BITMAP_BITS, 2 * BITMAP_BITS), 0);
    let big = w
        .create(OBJ_ROOT, b"lest", ObjectKind::File, &mut budget())
        .unwrap();
    let chunk = bytes(5, 8 << 20);
    // 136 Mio : la première feuille (127 Mio) déborde dans la deuxième.
    for i in 0..17u64 {
        w.write_at(big, i * (8 << 20), &chunk, &mut budget())
            .unwrap();
        w.sync().unwrap();
        if i == 15 {
            sane(&w);
        }
    }
    sane(&w);
    let fs = w.committed();
    assert!(fs.superblock().used_blocks > BITMAP_BITS);
    // Pleine, aux blocs de métadonnées rendus en chemin près.
    assert!(count(fs, 0, BITMAP_BITS) > BITMAP_BITS - 600);
    assert!(count(fs, BITMAP_BITS, 2 * BITMAP_BITS) > 2000);
    // De petites générations pendant que le curseur est dans la deuxième
    // feuille, puis au remontage (curseur revenu au début, première
    // feuille pleine).
    let small = w
        .create(OBJ_ROOT, b"petit", ObjectKind::File, &mut budget())
        .unwrap();
    for i in 0..3u64 {
        w.write_at(small, i * 70_000, &chunk[..9000], &mut budget())
            .unwrap();
        w.sync().unwrap();
        sane(&w);
    }
    // Remontage : le curseur revient au début, les métadonnées neuves
    // retournent dans les trous de la première feuille.
    let mut w = FsWriter::mount(w.into_device(), WriteOptions::default()).unwrap();
    w.write_at(small, 300_000, &chunk[..9000], &mut budget())
        .unwrap();
    w.sync().unwrap();
    sane(&w);
    assert!(count(w.committed(), 0, BITMAP_BITS) > BITMAP_BITS - 600);
    // Tout supprimer : la deuxième feuille, vidée, disparaît ; la première
    // ne garde que les métadonnées.
    w.remove(OBJ_ROOT, b"lest", &mut budget()).unwrap();
    w.remove(OBJ_ROOT, b"petit", &mut budget()).unwrap();
    w.sync().unwrap();
    sane(&w);
    // Une génération de plus : les blocs des métadonnées de la génération
    // d'avant, restés dans la deuxième feuille, sont rendus à leur tour.
    let mut w = FsWriter::mount(w.into_device(), WriteOptions::default()).unwrap();
    for name in [b"a", b"b"] {
        w.create(OBJ_ROOT, name, ObjectKind::Directory, &mut budget())
            .unwrap();
        w.sync().unwrap();
        sane(&w);
    }
    let fs = w.committed();
    assert_eq!(count(fs, BITMAP_BITS, 2 * BITMAP_BITS), 0);
    assert!(fs.superblock().used_blocks < 40);
    assert_eq!(
        count(fs, 0, n),
        fs.superblock().used_blocks,
        "la carte compte ce que le superbloc annonce"
    );
}

/// La table des objets gagne deux niveaux dans une seule validation :
/// 16 200 créations en attente font passer sa capacité de 127 à 127³.
#[test]
#[cfg_attr(miri, ignore = "16 200 objets : hors de portée de Miri")]
fn the_object_table_grows_two_levels_in_one_commit() {
    let n = 20_000;
    let mut dev = Sparse {
        blocks: n,
        ..Sparse::default()
    };
    build(&mut dev, &tree(&[("f", b"x")]), &options(n)).unwrap();
    let opts = WriteOptions {
        max_pending: 1 << 30,
        ..WriteOptions::default()
    };
    let mut w = FsWriter::mount(dev, opts).unwrap();
    assert_eq!(w.committed().superblock().object_table.level, 0);
    let mut ids = Vec::new();
    for i in 0..16_200u32 {
        let name = format!("o{i:05}");
        ids.push(
            w.create(OBJ_ROOT, name.as_bytes(), ObjectKind::File, &mut budget())
                .unwrap(),
        );
    }
    w.sync().unwrap();
    sane(&w);
    assert_eq!(w.committed().superblock().object_table.level, 2);
    // Le fichier d'avant et les nouveaux, du premier au dernier.
    let f = w.lookup(OBJ_ROOT, b"f", &mut budget()).unwrap().0;
    assert_eq!(w.stat(f, &mut budget()).unwrap().size, 1);
    for i in [0usize, 100, 126, 127, 16_128, 16_129, 16_199] {
        let name = format!("o{i:05}");
        let found = w.lookup(OBJ_ROOT, name.as_bytes(), &mut budget()).unwrap();
        assert_eq!(found, (ids[i], ObjectKind::File));
        assert_eq!(w.stat(ids[i], &mut budget()).unwrap().size, 0);
    }
    // Et la table se modifie encore, sous sa nouvelle racine.
    w.remove(OBJ_ROOT, b"o00050", &mut budget()).unwrap();
    w.remove(OBJ_ROOT, b"o16150", &mut budget()).unwrap();
    w.sync().unwrap();
    sane(&w);
}

/// Une validation dont les objets épuisent la première feuille de la carte
/// juste avant l'écriture de la carte elle-même : les blocs de la carte
/// tombent dans une feuille que la validation n'avait pas encore touchée,
/// et la carte doit refaire un tour pour s'y décrire. Faute de connaître
/// le nombre exact de blocs de métadonnées, chaque décalage est essayé.
#[test]
#[cfg_attr(miri, ignore = "127 Mio écrits : hors de portée de Miri")]
fn the_space_map_takes_another_round_when_its_own_blocks_open_a_leaf() {
    let n = BITMAP_BITS + 1000;
    let mut dev = Sparse {
        blocks: n,
        ..Sparse::default()
    };
    build(&mut dev, &tree(&[("f", b"x")]), &options(n)).unwrap();
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    // Un lest laisse 600 blocs libres dans la première feuille : les
    // validations du remplissage n'en atteignent pas le bout.
    let used = w.committed().superblock().used_blocks;
    let mut left = usize::try_from(BITMAP_BITS - used - 600).unwrap() * BLOCK_SIZE;
    let big = w
        .create(OBJ_ROOT, b"lest", ObjectKind::File, &mut budget())
        .unwrap();
    let chunk = bytes(6, 8 << 20);
    let mut at = 0u64;
    while left > 0 {
        let len = left.min(chunk.len());
        w.write_at(big, at, &chunk[..len], &mut budget()).unwrap();
        w.sync().unwrap();
        at += len as u64;
        left -= len;
    }
    // Remontage et une petite génération : les métadonnées vivantes sont
    // toutes dans la première feuille, la seconde ne porte que ses
    // superblocs.
    let mut w = FsWriter::mount(w.into_device(), WriteOptions::default()).unwrap();
    w.create(OBJ_ROOT, b"amorce", ObjectKind::File, &mut budget())
        .unwrap();
    w.sync().unwrap();
    sane(&w);
    assert_eq!(count(w.committed(), BITMAP_BITS, n), 2);
    let free = BITMAP_BITS - count(w.committed(), 0, BITMAP_BITS);
    assert!((300..600).contains(&free), "{free}");
    let dev = w.into_device();
    let mut opened = 0;
    for d in 4..12u64 {
        let mut w = FsWriter::mount(dev.clone(), WriteOptions::default()).unwrap();
        // Des fichiers d'un bloc : un bloc de données et un nœud chacun.
        for i in 0..(free - d) / 2 {
            let f = w
                .create(
                    OBJ_ROOT,
                    format!("p{i:03}").as_bytes(),
                    ObjectKind::File,
                    &mut budget(),
                )
                .unwrap();
            w.write_at(f, 0, &chunk[..4096], &mut budget()).unwrap();
        }
        w.sync().unwrap();
        sane(&w);
        let fs = w.committed();
        let (first, second) = (count(fs, 0, BITMAP_BITS), count(fs, BITMAP_BITS, n));
        // La première feuille pleine aux blocs rendus près, la seconde
        // entamée de trois blocs au plus : ceux de la carte.
        assert!(first > BITMAP_BITS - 20, "{first}");
        opened += u32::from((3..=5).contains(&second));
    }
    assert!(opened > 0);
}

/// Un volume de trois feuilles de carte rempli jusqu'au refus par le
/// domaine système : chaque fichier se tronque puis se supprime, seul,
/// alors que la troncature d'un fichier à cheval sur deux feuilles réécrit
/// plus de blocs de carte que l'écriture qui a rempli le volume (5.11).
#[test]
#[cfg_attr(miri, ignore = "250 Mio écrits : hors de portée de Miri")]
fn a_full_volume_of_three_map_leaves_still_releases_every_file() {
    let n = 2 * BITMAP_BITS + 600;
    let mut dev = Sparse {
        blocks: n,
        ..Sparse::default()
    };
    build(&mut dev, &tree(&[("f", b"x")]), &options(n)).unwrap();
    let opts = WriteOptions {
        max_pending: 64 << 20,
        ..WriteOptions::default()
    };
    let mut w = FsWriter::mount(dev, opts).unwrap();
    let chunk = bytes(9, 3 << 20);
    let mut names = Vec::new();
    // Des fichiers de 12 Mio, puis de plus en plus petits, jusqu'au refus.
    for size in [12usize << 20, 1 << 20, 64 << 10, 4096, 0] {
        loop {
            let name = format!("g{:03}", names.len());
            let done = w
                .create(OBJ_ROOT, name.as_bytes(), ObjectKind::File, &mut budget())
                .and_then(|f| {
                    (0..size).step_by(chunk.len()).try_for_each(|at| {
                        let len = chunk.len().min(size - at);
                        w.write_at(f, at as u64, &chunk[..len], &mut budget())
                    })
                });
            if done.and_then(|()| w.sync().map(drop)) != Ok(()) {
                w.discard().unwrap();
                break;
            }
            names.push(name);
        }
    }
    let sb = w.committed().superblock();
    let free = sb.total_blocks - sb.used_blocks;
    assert!(
        names.len() > 25 && free < 560,
        "{} fichiers, {free}",
        names.len()
    );
    sane(&w);
    for name in &names {
        let f = w
            .lookup(OBJ_ROOT, name.as_bytes(), &mut budget())
            .unwrap()
            .0;
        w.truncate(f, 0, &mut budget()).unwrap();
        w.sync().unwrap();
        w.remove(OBJ_ROOT, name.as_bytes(), &mut budget()).unwrap();
        w.sync().unwrap();
    }
    sane(&w);
    assert!(w.committed().superblock().used_blocks < 40);
}
