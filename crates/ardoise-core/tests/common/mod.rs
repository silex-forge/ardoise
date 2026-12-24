//! Outils communs des tests du cœur.
#![allow(dead_code)]

pub mod chiffre;
pub mod forge;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use ardoise_core::*;
use ardoise_format::Block;

/// Arborescence de test : `[("a/b", b"contenu")]`, dossiers créés au besoin ;
/// un chemin terminé par `/` est un dossier vide.
pub fn tree(spec: &[(&str, &[u8])]) -> Dir {
    let mut root = Dir::new();
    for (path, content) in spec {
        let parts: Vec<&str> = path.split('/').collect();
        let mut d = &mut root;
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            let last = i == parts.len() - 1;
            if last {
                d.entries
                    .insert(part.as_bytes().to_vec(), Entry::File(content.to_vec()));
            } else {
                let e = d
                    .entries
                    .entry(part.as_bytes().to_vec())
                    .or_insert_with(|| Entry::Dir(Dir::new()));
                d = match e {
                    Entry::Dir(d) => d,
                    Entry::File(_) | Entry::Stream { .. } => panic!("{path}"),
                };
            }
        }
    }
    root
}

pub fn options(total_blocks: u64) -> BuildOptions {
    BuildOptions {
        total_blocks,
        uuid: [0xA5; 16],
        time: 1_765_000_000_000_000_000,
        reserved_blocks: None,
    }
}

pub fn image(spec: &[(&str, &[u8])], total_blocks: u64) -> MemDevice {
    let mut dev = MemDevice::new(total_blocks);
    build(&mut dev, &tree(spec), &options(total_blocks)).expect("build");
    dev
}

pub fn budget() -> Budget {
    Budget::new(1 << 20)
}

/// Périphérique qui compte ses lectures.
pub struct Counting<D> {
    pub inner: D,
    pub reads: AtomicU64,
}

impl<D: BlockDevice> Counting<D> {
    pub fn new(inner: D) -> Self {
        Self {
            inner,
            reads: AtomicU64::new(0),
        }
    }
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }
}

impl<D: BlockDevice> BlockDevice for Counting<D> {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read_block(index, buf)
    }
}

/// Contenu pseudo-aléatoire déterministe, huit octets par pas du
/// générateur : un octet par pas coûtait 11 s pour 128 Kio sous Miri, à
/// fabriquer avant chaque essai de lecture ; huit, moins de 4 s.
pub fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Lit un fichier entier par `read_at`.
pub fn read_all<D: BlockDevice>(fs: &Filesystem<D>, id: u64) -> Vec<u8> {
    let st = fs.stat(id, &mut budget()).unwrap();
    let mut out = vec![0u8; st.size as usize];
    let n = fs.read_at(id, 0, &mut out, &mut budget()).unwrap();
    assert_eq!(n, out.len());
    out
}

pub fn walk_names(map: &BTreeMap<Vec<u8>, Entry>) -> Vec<Vec<u8>> {
    map.keys().cloned().collect()
}
