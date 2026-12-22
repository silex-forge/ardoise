//! Gros fichiers (0.20.0) : un fichier bien plus grand que la mémoire en
//! attente s'écrit par morceaux, validés au fur et à mesure. Ce qui reste
//! en mémoire après une validation ne grandit pas avec le fichier.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_core::*;
use ardoise_format::{OBJ_ROOT, ObjectKind};
use common::*;

/// Borne de la mémoire en attente, et taille du fichier : quatre fois la
/// borne sous Miri (1 Mio), soixante-quatre fois sinon (16 Mio).
const MAX_PENDING: u64 = 256 << 10;
const TOTAL: u64 = if cfg!(miri) { 1 << 20 } else { 16 << 20 };

#[test]
fn a_file_much_larger_than_pending_memory_is_written_piece_by_piece() {
    let blocks = TOTAL / 4096 * 2;
    let mut dev = MemDevice::new(blocks);
    build(&mut dev, &Dir::new(), &options(blocks)).unwrap();
    let opts = WriteOptions {
        max_pending: MAX_PENDING,
        ..WriteOptions::default()
    };
    let mut w = FsWriter::mount(dev, opts).unwrap();
    let f = w
        .create(OBJ_ROOT, b"gros", ObjectKind::File, &mut budget())
        .unwrap();
    let piece: Vec<u8> = (0..64 << 10).map(|i: u32| ((i * 31) >> 3) as u8).collect();
    let total = TOTAL;
    let mut at = 0;
    let mut after_sync = Vec::new();
    while at < total {
        let r = w.write_at(f, at, &piece, &mut budget());
        assert!(r.is_ok(), "à {} Kio : {r:?}", at >> 10);
        at += piece.len() as u64;
        if at % (128 << 10) == 0 {
            w.sync().unwrap();
            after_sync.push(w.pending_memory());
        }
    }
    // Après chaque validation, la mémoire tenue reste celle du début.
    let first = after_sync[0];
    let last = *after_sync.last().unwrap();
    assert!(
        last <= first + 4096,
        "{first} octets au début, {last} à la fin"
    );
    let fs = Filesystem::mount(w.into_device()).unwrap();
    assert_eq!(fs.stat(f, &mut budget()).unwrap().size, total);
    let mut back = vec![0; piece.len()];
    fs.read_at(f, total - piece.len() as u64, &mut back, &mut budget())
        .unwrap();
    assert_eq!(back, piece);
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
}
