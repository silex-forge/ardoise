//! Image de référence figée : arborescence fixe, UUID et heure fixes. Le
//! dépôt verse l'image (`tests/vecteurs/reference.img`) et sa liste
//! (`tests/vecteurs/reference.txt`) ; un test exige que la construction la
//! refasse à l'octet, et une lecture indépendante en Python (`check.sh`)
//! doit en tirer la même liste.

use ardoise_core::{
    BlockDevice, Budget, BuildOptions, Dir, Entry, Filesystem, MAX_LIST, MemDevice, build,
};
use ardoise_format::OBJ_ROOT;
use ardoise_format::crc32c::crc32c;

/// Taille de l'image de référence, en blocs.
pub const REFERENCE_BLOCKS: u64 = 128;

fn det(seed: u32, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (s >> 16) as u8
        })
        .collect()
}

/// Arborescence de référence.
#[must_use]
pub fn reference_tree() -> Dir {
    let mut docs = Dir::new();
    let mut ete = Dir::new();
    ete.entries
        .insert("notes.md".as_bytes().to_vec(), Entry::File(det(1, 5000)));
    docs.entries
        .insert("été".as_bytes().to_vec(), Entry::Dir(ete));
    docs.entries
        .insert(b"grand.bin".to_vec(), Entry::File(det(2, 70_000)));
    docs.entries
        .insert(b"limite".to_vec(), Entry::File(det(3, 3072)));
    let mut wide = Dir::new();
    for i in 0..40u32 {
        let mut name = format!("{i:02}-").into_bytes();
        name.extend(std::iter::repeat_n(b'x', 120));
        wide.entries
            .insert(name, Entry::File(det(10 + i, i as usize)));
    }
    let mut root = Dir::new();
    root.entries.insert(
        b"bonjour.txt".to_vec(),
        Entry::File(b"Bonjour, Ardoise !\n".to_vec()),
    );
    root.entries
        .insert(b"vide".to_vec(), Entry::File(Vec::new()));
    root.entries
        .insert(b"rien".to_vec(), Entry::Dir(Dir::new()));
    root.entries.insert(b"docs".to_vec(), Entry::Dir(docs));
    root.entries.insert(b"large".to_vec(), Entry::Dir(wide));
    root
}

/// Image de référence.
#[must_use]
pub fn reference_image() -> MemDevice {
    let mut dev = MemDevice::new(REFERENCE_BLOCKS);
    build(
        &mut dev,
        &reference_tree(),
        &BuildOptions {
            total_blocks: REFERENCE_BLOCKS,
            uuid: *b"ardoise-vecteurs",
            time: 1_765_411_200_000_000_000,
            reserved_blocks: None,
        },
    )
    .expect("image de référence");
    dev
}

/// Liste d'un volume : une ligne `chemin<TAB>genre<TAB>taille<TAB>crc32c`
/// par objet, en préordre, entrées dans l'ordre des octets ; `crc32c` du
/// contenu pour un fichier, `-` pour un dossier.
#[must_use]
pub fn listing<D: BlockDevice>(fs: &Filesystem<D>) -> String {
    let mut out = String::new();
    let mut b = Budget::new(1 << 30);
    walk(fs, "", OBJ_ROOT, &mut b, &mut out);
    out
}

fn walk<D: BlockDevice>(
    fs: &Filesystem<D>,
    prefix: &str,
    dir: u64,
    b: &mut Budget,
    out: &mut String,
) {
    let mut after: Option<Vec<u8>> = None;
    loop {
        let entries = fs.list(dir, after.as_deref(), MAX_LIST, b).expect("liste");
        let Some(last) = entries.last() else { return };
        after = Some(last.name.clone());
        for e in &entries {
            let path = format!("{prefix}{}", String::from_utf8_lossy(&e.name));
            let st = fs.stat(e.object, b).expect("stat");
            if st.kind == ardoise_format::ObjectKind::Directory {
                out.push_str(&format!("{path}/\td\t{}\t-\n", st.size));
                walk(fs, &format!("{path}/"), e.object, b, out);
            } else {
                let mut buf = vec![0u8; usize::try_from(st.size).expect("taille")];
                let mut done = 0;
                while let Some(rest) = buf.get_mut(done..).filter(|r| !r.is_empty()) {
                    let n = fs.read_at(e.object, done as u64, rest, b).expect("lecture");
                    assert!(n > 0, "lecture courte");
                    done += n;
                }
                out.push_str(&format!("{path}\tf\t{}\t{:08x}\n", st.size, crc32c(&buf)));
            }
        }
    }
}
