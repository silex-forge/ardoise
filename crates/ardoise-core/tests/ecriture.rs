//! Écriture, sur un disque en mémoire : le chemin complet d'une validation,
//! petit, pour que Miri le parcoure. Les campagnes (modèle de référence,
//! coupures de courant) vivent dans `ardoise-sim`.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use ardoise_core::{
    Budget, BuildOptions, CheckLimits, Dir, Error, Filesystem, FsWriter, MemDevice, Op,
    ScrubCursor, WriteOptions, build, check,
};
use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};

fn budget() -> Budget {
    Budget::new(1 << 20)
}

fn writer(blocks: u64) -> FsWriter<MemDevice> {
    let mut dev = MemDevice::new(blocks);
    let opts = BuildOptions {
        total_blocks: blocks,
        uuid: [3; 16],
        time: 1_000,
        reserved_blocks: None,
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    FsWriter::mount(dev, WriteOptions::default()).unwrap()
}

/// Exige un volume sain au remontage. Hors de Miri seulement : montage et
/// vérification complète y coûtent une demi-minute par appel, et d'autres
/// tests les y passent déjà.
fn sane(w: &FsWriter<MemDevice>) {
    if cfg!(miri) {
        return;
    }
    let fs = Filesystem::mount(w.committed().device()).unwrap();
    let r = check(&fs, &CheckLimits::default());
    assert!(r.errors.is_empty() && !r.truncated, "{:?}", r.errors);
}

/// Valide, puis exige un volume sain.
fn sync(w: &mut FsWriter<MemDevice>) {
    w.sync().unwrap();
    sane(w);
}

fn read(w: &FsWriter<MemDevice>, id: u64) -> Vec<u8> {
    let size = usize::try_from(w.stat(id, &mut budget()).unwrap().size).unwrap();
    let mut out = vec![0xFF; size];
    assert_eq!(w.read_at(id, 0, &mut out, &mut budget()), Ok(size));
    out
}

#[test]
fn a_file_is_created_written_validated_and_read_back() {
    let mut w = writer(64);
    let d = w
        .create(OBJ_ROOT, b"d", ObjectKind::Directory, &mut budget())
        .unwrap();
    let f = w.create(d, b"f", ObjectKind::File, &mut budget()).unwrap();
    w.write_at(f, 0, b"en ligne", &mut budget()).unwrap();
    // Lisible avant la validation, et après.
    assert_eq!(read(&w, f), b"en ligne");
    sync(&mut w);
    assert_eq!(read(&w, f), b"en ligne");
    // Hors du nœud : une étendue, puis un trou, puis une autre.
    let big: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    w.write_at(f, 0, &big, &mut budget()).unwrap();
    w.write_at(f, 70_000, b"loin", &mut budget()).unwrap();
    sync(&mut w);
    let got = read(&w, f);
    assert_eq!(got.len(), 70_004);
    assert_eq!(&got[..5000], &big[..]);
    assert!(got[5000..70_000].iter().all(|b| *b == 0));
    assert_eq!(&got[70_000..], b"loin");
    assert_eq!(w.stat(f, &mut budget()).unwrap().blocks, 4);
    assert_eq!(w.resolve(b"/d/f", &mut budget()), Ok((f, ObjectKind::File)));
    // Remontage : la même chose.
    let w = FsWriter::mount(w.into_device(), WriteOptions::default()).unwrap();
    assert_eq!(read(&w, f), got);
    sane(&w);
}

#[test]
fn a_shrunk_file_reads_zeros_where_it_grows_again() {
    let mut w = writer(64);
    let f = w
        .create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget())
        .unwrap();
    w.write_at(f, 0, &[0xAA; 9000], &mut budget()).unwrap();
    sync(&mut w);
    w.truncate(f, 5000, &mut budget()).unwrap();
    sync(&mut w);
    w.truncate(f, 9000, &mut budget()).unwrap();
    sync(&mut w);
    let got = read(&w, f);
    assert!(got[..5000].iter().all(|b| *b == 0xAA));
    // Rien de l'ancien contenu du bloc gardé ne revient.
    assert!(got[5000..].iter().all(|b| *b == 0));
    sane(&w);
}

/// Un dossier « a » et son fichier « f » de deux blocs, validés.
fn with_a_file() -> (FsWriter<MemDevice>, u64, u64) {
    let mut w = writer(64);
    let a = w
        .create(OBJ_ROOT, b"a", ObjectKind::Directory, &mut budget())
        .unwrap();
    let f = w.create(a, b"f", ObjectKind::File, &mut budget()).unwrap();
    w.write_at(f, 0, &[7; 6000], &mut budget()).unwrap();
    sync(&mut w);
    (w, a, f)
}

#[test]
fn a_batch_is_all_or_nothing_and_moves_a_name() {
    let (mut w, a, f) = with_a_file();
    let ops = [
        Op::CreateDir {
            dir: OBJ_ROOT,
            name: b"b",
        },
        Op::Rename {
            from_dir: a,
            from_name: b"f",
            to_dir: OBJ_ROOT,
            to_name: b"g",
            replace: false,
        },
        Op::Remove {
            dir: OBJ_ROOT,
            name: b"absent",
        },
    ];
    assert_eq!(w.apply(&ops, &mut budget()), Err(Error::NotFound));
    assert!(!w.pending());
    assert_eq!(w.lookup(a, b"f", &mut budget()), Ok((f, ObjectKind::File)));
    w.apply(&ops[..2], &mut budget()).unwrap();
    sync(&mut w);
    assert_eq!(w.lookup(a, b"f", &mut budget()), Err(Error::NotFound));
    assert_eq!(w.stat(f, &mut budget()).unwrap().parent, OBJ_ROOT);
    let names: Vec<_> = w
        .list(OBJ_ROOT, None, 10, &mut budget())
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, vec![b"a".to_vec(), b"b".to_vec(), b"g".to_vec()]);
}

#[test]
fn removed_names_give_their_blocks_back() {
    let (mut w, a, _) = with_a_file();
    let used = w.committed().superblock().used_blocks;
    assert_eq!(
        w.remove(OBJ_ROOT, b"a", &mut budget()),
        Err(Error::NotEmpty)
    );
    w.remove(a, b"f", &mut budget()).unwrap();
    w.remove(OBJ_ROOT, b"a", &mut budget()).unwrap();
    sync(&mut w);
    // Le fichier (nœud et deux blocs), le dossier « a » (nœud et feuille)
    // et la feuille de la racine, vide, sont rendus.
    assert_eq!(w.committed().superblock().used_blocks, used - 3 - 2 - 1);
    assert!(
        w.list(OBJ_ROOT, None, 10, &mut budget())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_directory_splits_its_leaves_and_a_quota_stops_it() {
    let mut w = writer(96);
    let dom = w.create_domain(12, 1, 1, DomainKind::Data).unwrap();
    let d = w
        .create(OBJ_ROOT, b"d", ObjectKind::Directory, &mut budget())
        .unwrap();
    w.set_domain(d, dom, &mut budget()).unwrap();
    // Des noms de 250 octets : une feuille en porte quinze.
    let name = |i: u8| [b'a' + i; 250];
    let n = if cfg!(miri) { 6 } else { 40 };
    let mut made = 0u8;
    for i in 0..n {
        match w.create(d, &name(i % 26), ObjectKind::Directory, &mut budget()) {
            Ok(_) => made += 1,
            Err(Error::Exists) => {}
            Err(e) => {
                assert_eq!(e, Error::QuotaExceeded);
                break;
            }
        }
    }
    sync(&mut w);
    sane(&w);
    let usage = w.domains()[dom as usize].usage;
    assert!(usage <= 12);
    assert_eq!(
        w.list(d, None, 100, &mut budget()).unwrap().len(),
        usize::from(made)
    );
    if !cfg!(miri) {
        // Dix sous-dossiers, la feuille, le dossier : le onzième est refusé.
        assert_eq!((made, usage), (10, 12));
    }
}

#[test]
fn scrub_walks_the_volume_and_finds_a_damaged_block() {
    let mut w = writer(64);
    let f = w
        .create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget())
        .unwrap();
    w.write_at(f, 0, &[5; 9000], &mut budget()).unwrap();
    sync(&mut w);
    sane(&w);
    let mut cursor = ScrubCursor::default();
    let step = w.scrub_step(&mut cursor);
    assert!(step.done && step.errors.is_empty() && step.repaired == 0);
    assert!(step.blocks_read >= w.committed().superblock().used_blocks);
    let extent = w.committed().extents(f, &mut budget()).unwrap()[0];
    let mut dev = w.into_device();
    dev.block_mut(extent.physical + 1).unwrap()[9] ^= 0x40;
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    let step = w.scrub_step(&mut ScrubCursor::default());
    assert_eq!(step.errors.len(), 1);
    assert!(matches!(step.errors[0], Error::Corrupted { object, .. } if object == f));
}
