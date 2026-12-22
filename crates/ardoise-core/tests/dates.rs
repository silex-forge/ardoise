//! Dates de création et de modification (0.20.0) : heures UTC venues de
//! l'horloge donnée à l'écrivain, 0 = inconnue, jamais inventées ; un
//! volume d'avant se lit avec des dates inconnues et devient daté à sa
//! première validation (fonction incompatible 1).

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

use ardoise_core::*;
use ardoise_format::{
    Block, INCOMPAT_DATES, INCOMPAT_ENCRYPTION, MAGIC, OBJ_ROOT, ObjectKind, crc32c::crc32c,
};
use common::*;

/// 2025-12-06 vers 05 h 46 UTC, en ns.
const T1: u64 = 1_765_000_000_000_000_000;
const T2: u64 = T1 + 60_000_000_000;
const T0: u64 = T1 - 3_600_000_000_000;

const LEGACY: &[u8] = include_bytes!("../../../tests/vecteurs/reference-0.19.img");

fn dated_writer(time: u64) -> FsWriter<MemDevice> {
    let mut dev = MemDevice::new(256);
    let opts = BuildOptions {
        time,
        ..options(256)
    };
    build(&mut dev, &tree(&[("a.txt", b"abc"), ("d/", b"")]), &opts).unwrap();
    FsWriter::mount(dev, WriteOptions::default()).unwrap()
}

fn sound<D: BlockDevice>(fs: &Filesystem<D>) {
    let report = check(fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

#[test]
fn a_fresh_volume_is_dated_by_its_build_time() {
    let w = dated_writer(T1);
    let fs = w.committed();
    assert_ne!(fs.superblock().incompat & INCOMPAT_DATES, 0);
    for path in [&b""[..], b"a.txt", b"d"] {
        let (id, _) = fs.resolve(path, &mut budget()).unwrap();
        let st = fs.stat(id, &mut budget()).unwrap();
        assert_eq!((st.created, st.modified), (Some(T1), Some(T1)), "{path:?}");
    }
    sound(fs);
}

#[test]
fn a_volume_built_without_time_has_unknown_dates() {
    let w = dated_writer(0);
    let fs = w.committed();
    let (id, _) = fs.resolve(b"a.txt", &mut budget()).unwrap();
    let st = fs.stat(id, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (None, None));
    sound(fs);
}

#[test]
fn creation_and_modification_follow_the_clock_never_invented() {
    let mut w = dated_writer(T1);
    w.set_clock(T2);
    let f = w
        .create(OBJ_ROOT, b"n", ObjectKind::File, &mut budget())
        .unwrap();
    let st = w.stat(f, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (Some(T2), Some(T2)));
    // L'horloge recule (heure remise) : la modification la suit, sans
    // nanoseconde inventée, la création ne bouge pas.
    w.set_clock(T0);
    w.write_at(f, 0, b"x", &mut budget()).unwrap();
    let st = w.stat(f, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (Some(T2), Some(T0)));
    // Plus d'heure : la modification devient inconnue, pas l'ancienne.
    w.set_clock(0);
    w.write_at(f, 0, b"y", &mut budget()).unwrap();
    let st = w.stat(f, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (Some(T2), None));
    let g = w
        .create(OBJ_ROOT, b"sans-heure", ObjectKind::File, &mut budget())
        .unwrap();
    let st = w.stat(g, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (None, None));
    // Le dossier qui reçoit une entrée est modifié lui aussi.
    w.set_clock(T2);
    w.create(OBJ_ROOT, b"m", ObjectKind::File, &mut budget())
        .unwrap();
    let root = w.stat(OBJ_ROOT, &mut budget()).unwrap();
    assert_eq!((root.created, root.modified), (Some(T1), Some(T2)));
    w.sync().unwrap();
    let w = FsWriter::mount(w.into_device(), WriteOptions::default()).unwrap();
    let st = w.stat(f, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (Some(T2), None));
    sound(w.committed());
}

#[test]
fn a_writer_mounted_without_a_clock_writes_unknown_not_the_last_commit_time() {
    let w = dated_writer(T1);
    let mut w = FsWriter::mount(w.into_device(), WriteOptions::default()).unwrap();
    let f = w
        .create(OBJ_ROOT, b"n", ObjectKind::File, &mut budget())
        .unwrap();
    let st = w.stat(f, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (None, None));
}

#[test]
fn a_volume_from_before_reads_unknown_dates_then_becomes_dated() {
    let fs = Filesystem::mount(MemDevice::from_bytes(LEGACY)).unwrap();
    assert_eq!(fs.superblock().incompat & INCOMPAT_DATES, 0);
    let (id, _) = fs.resolve(b"bonjour.txt", &mut budget()).unwrap();
    let st = fs.stat(id, &mut budget()).unwrap();
    // Heures d'une horloge sans repère : inconnues, pas 1970 ni le démarrage.
    assert_eq!((st.created, st.modified), (None, None));

    let mut w = FsWriter::mount(fs.into_device(), WriteOptions::default()).unwrap();
    w.set_clock(T2);
    w.write_at(id, 0, b"B", &mut budget()).unwrap();
    w.sync().unwrap();
    let fs = Filesystem::mount(w.into_device()).unwrap();
    assert_ne!(fs.superblock().incompat & INCOMPAT_DATES, 0);
    assert_eq!(fs.superblock().incompat & INCOMPAT_ENCRYPTION, 0);
    let st = fs.stat(id, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (None, Some(T2)));
    // Ce qui n'a pas été touché reste inconnu.
    let (other, _) = fs.resolve(b"docs/grand.bin", &mut budget()).unwrap();
    let st = fs.stat(other, &mut budget()).unwrap();
    assert_eq!((st.created, st.modified), (None, None));
    sound(&fs);
}

/// Retire la fonction des dates de chaque copie du superbloc, somme
/// refaite.
fn drop_dates_feature(dev: &mut MemDevice) {
    for i in 0..dev.block_count() {
        let mut b: Block = [0; 4096];
        dev.read_block(i, &mut b).unwrap();
        if b[..8] != MAGIC {
            continue;
        }
        b[20] &= !(INCOMPAT_DATES as u8);
        let sum = crc32c(&b[..4088]);
        b[4088..].copy_from_slice(&u64::from(sum).to_le_bytes());
        dev.write_block(i, &b).unwrap();
    }
}

#[test]
fn check_refuses_a_dated_node_on_a_volume_without_the_feature() {
    let w = dated_writer(T1);
    let mut dev = w.into_device();
    drop_dates_feature(&mut dev);
    let fs = Filesystem::mount(dev).unwrap();
    let report = check(&fs, &CheckLimits::default());
    assert!(!report.errors.is_empty());
}
