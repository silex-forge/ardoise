//! Place libre d'un compte (0.20.0) : ce que [`FsWriter::available_blocks`]
//! annonce est ce qu'une écriture peut prendre avant `NoSpace`, à
//! quelques blocs de métadonnées près.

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
use ardoise_format::{OBJ_ROOT, ObjectKind};
use common::*;

/// Blocs de métadonnées qu'une écriture d'un fichier neuf peut ajouter :
/// nœud, feuilles d'étendues, chemin de la table des objets, dossier.
const METADATA: u64 = 16;

fn writer() -> FsWriter<MemDevice> {
    let mut dev = MemDevice::new(512);
    build(&mut dev, &Dir::new(), &options(512)).unwrap();
    FsWriter::mount(dev, WriteOptions::default()).unwrap()
}

fn fill(w: &mut FsWriter<MemDevice>, name: &[u8], blocks: u64) -> Result<(), Error> {
    let f = w.create(OBJ_ROOT, name, ObjectKind::File, &mut budget())?;
    let chunk = vec![0x5A; 64 * 4096];
    let mut at = 0u64;
    let end = blocks * 4096;
    while at < end {
        let n = (end - at).min(chunk.len() as u64) as usize;
        w.write_at(f, at, &chunk[..n], &mut budget())?;
        at += n as u64;
    }
    Ok(())
}

#[test]
fn what_is_announced_is_what_a_write_can_take() {
    let mut w = writer();
    let free = w.available_blocks(0);
    assert!(free > METADATA && free < 512, "{free}");
    // Un peu moins que l'annonce : tient.
    fill(&mut w, b"a", free - METADATA).unwrap();
    w.sync().unwrap();
    let left = w.available_blocks(0);
    assert!(left <= METADATA, "{left}");
    // Un bloc de plus que ce qui reste : refusé.
    assert_eq!(fill(&mut w, b"b", left + 1), Err(Error::NoSpace));
}

#[test]
fn pending_writes_count_before_their_commit() {
    let mut w = writer();
    let free = w.available_blocks(0);
    fill(&mut w, b"a", 10).unwrap();
    let pending = w.available_blocks(0);
    assert!(free - pending >= 10, "{free} → {pending}");
}
