//! Construction en flux (relecture n° 1, m1) : les contenus désignés par
//! `Entry::Stream` sont lus de la source par morceaux d'au plus une
//! étendue, au moment de les écrire ; l'image est la même, à l'octet, que
//! celle construite depuis les contenus en mémoire.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_core::*;
use common::*;

/// Source en mémoire qui retient le plus grand morceau demandé.
struct Counting {
    files: Vec<Vec<u8>>,
    largest: usize,
    reads: u64,
}

impl ContentSource for Counting {
    fn read(&mut self, key: u64, offset: u64, buf: &mut [u8]) -> Result<(), BuildError> {
        self.largest = self.largest.max(buf.len());
        self.reads += 1;
        let f = self.files.get(key as usize).ok_or(BuildError::Io)?;
        let start = usize::try_from(offset).map_err(|_| BuildError::Io)?;
        let src = f.get(start..start + buf.len()).ok_or(BuildError::Io)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// Tailles autour des bords (en ligne, une étendue, l'arbre d'étendues) ;
/// sous Miri, sans l'arbre, et le plus gros fichier n'a que trois étendues,
/// la dernière partielle, au lieu de cinq (le test dépasserait le plafond
/// de durée).
fn sizes() -> Vec<usize> {
    if cfg!(miri) {
        vec![0, 1, 3072, 3073, 65536, 65537, 140_000]
    } else {
        vec![0, 1, 3072, 3073, 65536, 65537, 97 * 65536 + 5, 300_000]
    }
}

#[test]
fn streamed_build_equals_the_in_memory_build() {
    let files: Vec<Vec<u8>> = sizes()
        .into_iter()
        .enumerate()
        .map(|(i, n)| bytes(i as u64, n))
        .collect();
    let mut mem = Dir::new();
    let mut streamed = Dir::new();
    for (i, c) in files.iter().enumerate() {
        let name = format!("f{i}").into_bytes();
        mem.entries.insert(name.clone(), Entry::File(c.clone()));
        streamed.entries.insert(
            name,
            Entry::Stream {
                size: c.len() as u64,
                key: i as u64,
            },
        );
    }
    let total = if cfg!(miri) { 256 } else { 4096 };
    let mut a = MemDevice::new(total);
    build(&mut a, &mem, &options(total)).unwrap();
    let mut src = Counting {
        files,
        largest: 0,
        reads: 0,
    };
    let mut b = MemDevice::new(total);
    build_with(&mut b, &streamed, &options(total), &mut src).unwrap();
    assert_eq!(a, b, "même image à l'octet");
    // Jamais plus d'une étendue (64 Kio) en mémoire à la fois.
    assert_eq!(src.largest, 16 * 4096);
    assert!(src.reads > if cfg!(miri) { 4 } else { 100 });
}

#[test]
fn a_source_that_fails_or_a_missing_source_stops_the_build() {
    let mut root = Dir::new();
    root.entries
        .insert(b"a".to_vec(), Entry::Stream { size: 10, key: 7 });
    let mut src = Counting {
        files: Vec::new(),
        largest: 0,
        reads: 0,
    };
    let mut dev = MemDevice::new(64);
    assert_eq!(
        build_with(&mut dev, &root, &options(64), &mut src).map(|_| ()),
        Err(BuildError::Io)
    );
    // Sans source : `build` refuse un contenu désigné.
    assert_eq!(
        build(&mut dev, &root, &options(64)).map(|_| ()),
        Err(BuildError::Io)
    );
    // Un fichier annoncé au-delà de 2³² blocs est refusé avant toute
    // lecture.
    src.reads = 0;
    root.entries.insert(
        b"a".to_vec(),
        Entry::Stream {
            size: (1 << 44) + 1,
            key: 0,
        },
    );
    assert_eq!(
        build_with(&mut dev, &root, &options(64), &mut src).map(|_| ()),
        Err(BuildError::FileTooLarge)
    );
    assert_eq!(src.reads, 0);
    // Exactement 2³² blocs : permis par le format (le volume de 64 blocs
    // manque de place, mais ce n'est pas un fichier trop grand).
    root.entries.insert(
        b"a".to_vec(),
        Entry::Stream {
            size: 1 << 44,
            key: 0,
        },
    );
    let r = build_with(&mut dev, &root, &options(64), &mut src).map(|_| ());
    assert!(r.is_err() && r != Err(BuildError::FileTooLarge), "{r:?}");
}
