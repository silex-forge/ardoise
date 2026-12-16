//! Arborescences aléatoires : noms UTF-8 valides variés, tailles de fichiers
//! choisies autour des frontières du format (en ligne, étendues, arbre).

use std::collections::BTreeMap;

use ardoise_core::{Dir, Entry};

use crate::rng::{Rng, RngExt};

/// Morceaux de noms : ASCII, accents, écritures diverses, emoji.
const PIECES: &[&str] = &[
    "a", "b", "z", "0", "9", "-", "_", ".", " ", "é", "à", "ü", "ß", "Ж", "ж", "λ", "日", "本",
    "😀", "📁", "x", "README", "notes", "système",
];

/// Nom valide de 1 à `max` octets environ (jamais `.` ni `..`).
pub fn name(rng: &mut Rng, max: usize) -> Vec<u8> {
    loop {
        let mut s = String::new();
        let parts = 1 + rng.index(8);
        for _ in 0..parts {
            s.push_str(rng.pick(PIECES));
        }
        if rng.one_in(16) {
            s = "y".repeat(1 + rng.index(255));
        }
        let mut b = s.into_bytes();
        while b.len() > max.min(255) {
            b.pop();
        }
        if ardoise_format::validate_name(&b).is_ok() {
            return b;
        }
    }
}

/// Taille de fichier autour des frontières du format.
pub fn file_size(rng: &mut Rng, large: bool) -> usize {
    let edges = [
        0, 1, 3071, 3072, 3073, 4095, 4096, 4097, 65535, 65536, 65537,
    ];
    match rng.below(10) {
        0..=4 => rng.pick(&edges),
        5..=7 => rng.index(20_000),
        8 => rng.index(300_000),
        _ if large => 96 * 65536 + rng.index(200_000),
        _ => rng.index(9000),
    }
}

/// Arborescence aléatoire : au plus `budget` objets, profondeur ≤ `depth`.
pub fn tree(rng: &mut Rng, budget: usize, depth: usize, large: bool) -> Dir {
    let mut left = budget;
    dir(rng, &mut left, depth, large)
}

fn dir(rng: &mut Rng, left: &mut usize, depth: usize, large: bool) -> Dir {
    let mut entries = BTreeMap::new();
    let n = rng.index(12);
    for _ in 0..n {
        if *left == 0 {
            break;
        }
        *left -= 1;
        let nm = name(rng, 255);
        let e = if depth > 0 && rng.one_in(3) {
            Entry::Dir(dir(rng, left, depth - 1, large))
        } else {
            let big = large && rng.one_in(8);
            let len = file_size(rng, big);
            Entry::File(rng.bytes(len))
        };
        entries.insert(nm, e);
    }
    Dir { entries }
}

/// Ajoute à `root` de quoi faire naître des nœuds internes : un dossier de
/// `n` entrées aux noms longs et, si `big`, un fichier de plus de 127
/// étendues (arbre d'étendues à deux niveaux).
pub fn widen(rng: &mut Rng, root: &mut Dir, n: usize, big: bool) {
    let mut wide = BTreeMap::new();
    for i in 0..n {
        let mut nm = format!("{i:04}-").into_bytes();
        nm.extend(std::iter::repeat_n(b'w', 100 + rng.index(150)));
        let len = rng.index(64);
        wide.insert(nm, Entry::File(rng.bytes(len)));
    }
    root.entries
        .insert(b"large".to_vec(), Entry::Dir(Dir { entries: wide }));
    if big {
        let len = 128 * 65536 + rng.index(200_000);
        root.entries
            .insert(b"gros".to_vec(), Entry::File(rng.bytes(len)));
    }
}

/// Liste aplatie `(chemin, entrée)` d'une arborescence.
pub fn flatten(root: &Dir) -> Vec<(Vec<u8>, &Entry)> {
    let mut out = Vec::new();
    let mut stack: Vec<(Vec<u8>, &Dir)> = vec![(Vec::new(), root)];
    while let Some((prefix, d)) = stack.pop() {
        for (n, e) in &d.entries {
            let mut p = prefix.clone();
            if !p.is_empty() {
                p.push(b'/');
            }
            p.extend_from_slice(n);
            if let Entry::Dir(sub) = e {
                stack.push((p.clone(), sub));
            }
            out.push((p, e));
        }
    }
    out
}

/// Blocs suffisants pour construire `root` (large estimation).
pub fn blocks_needed(root: &Dir) -> u64 {
    let mut n = 64u64;
    for (_, e) in flatten(root) {
        n += 4;
        if let Entry::File(c) = e {
            n += (c.len() as u64).div_ceil(4096) + (c.len() as u64) / (127 * 65536) + 2;
        }
    }
    n * 2
}
