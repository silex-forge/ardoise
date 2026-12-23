//! Images faites par `mke2fs` sur l'hôte (`scripts/images-ext4.sh`),
//! relues et comparées à leur arbre source ; puis abîmées.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Once;

use ardoise_core::{BlockDevice, Budget, IoError};
use ardoise_ext4::{Error, Ext4, FileType, INCOMPAT_SUPPORTED, Inode, ROOT_INODE, Unsupported};
use ardoise_format::Block;
use gres_essai::Rng;

const IMAGES: [&str; 7] = [
    "defaut",
    "petit",
    "sanssomme",
    "enligne",
    "sansjournal",
    "enligne-nue",
    "vaste",
];

fn images() -> PathBuf {
    static MADE: Once = Once::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("target/ext4-images");
    MADE.call_once(|| {
        if !dir.join("pret").exists() {
            let made = std::process::Command::new(root.join("scripts/images-ext4.sh"))
                .arg(&dir)
                .output()
                .expect("scripts/images-ext4.sh (e2fsprogs, python3) est nécessaire à cet essai");
            assert!(
                made.status.success(),
                "{}",
                String::from_utf8_lossy(&made.stderr)
            );
        }
    });
    dir
}

fn image(name: &str) -> Vec<u8> {
    std::fs::read(images().join(format!("{name}.img"))).unwrap()
}

/// Une image en mémoire, avec des octets remplacés à la lecture.
struct Disk<'a> {
    bytes: &'a [u8],
    patches: Vec<(usize, u8)>,
}

impl BlockDevice for Disk<'_> {
    fn block_count(&self) -> u64 {
        (self.bytes.len() / 4096) as u64
    }

    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        let at = usize::try_from(index).map_err(|_| IoError)? * 4096;
        buf.copy_from_slice(self.bytes.get(at..at + 4096).ok_or(IoError)?);
        for &(offset, byte) in &self.patches {
            if (at..at + 4096).contains(&offset) {
                buf[offset - at] = byte;
            }
        }
        Ok(())
    }
}

fn mount<'a>(bytes: &'a [u8], patches: &[(usize, u8)]) -> Result<Ext4<Disk<'a>>, Error> {
    let disk = Disk {
        bytes,
        patches: patches.to_vec(),
    };
    Ext4::mount(disk, 0, bytes.len() as u64)
}

fn budget() -> Budget {
    Budget::new(1 << 20)
}

fn list(fs: &Ext4<Disk<'_>>, dir: &Inode) -> BTreeMap<Vec<u8>, (u32, Option<FileType>)> {
    let mut out = BTreeMap::new();
    fs.for_each(dir, &mut budget(), &mut |entry| {
        assert!(
            out.insert(entry.name.to_vec(), (entry.ino, entry.kind))
                .is_none()
        );
        true
    })
    .unwrap();
    out
}

fn read_all(fs: &Ext4<Disk<'_>>, inode: &Inode) -> Vec<u8> {
    // Par morceaux de taille impaire : toutes les coupes de bloc passent.
    let mut out = Vec::new();
    let mut buf = [0u8; 1777];
    loop {
        let n = fs
            .read_at(inode, out.len() as u64, &mut buf, &mut budget())
            .unwrap();
        out.extend_from_slice(&buf[..n]);
        if n < buf.len() {
            return out;
        }
    }
}

/// Compare le dossier `dir` du volume au dossier `host` de l'arbre source ;
/// rend le nombre d'objets comparés.
fn compare(fs: &Ext4<Disk<'_>>, dir: &Inode, host: &Path) -> usize {
    let mut expected = BTreeMap::new();
    for entry in std::fs::read_dir(host).unwrap() {
        let entry = entry.unwrap();
        expected.insert(entry.file_name().as_bytes().to_vec(), entry.path());
    }
    let mut found = list(fs, dir);
    // À la racine, `mke2fs` ajoute son dossier des objets retrouvés.
    found.remove(b"lost+found".as_slice());
    assert_eq!(
        found.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>(),
        "{host:?}"
    );
    let mut count = 0;
    for (name, (ino, kind)) in found {
        let path = &expected[&name];
        let inode = fs.inode(ino, &mut budget()).unwrap();
        // Sans `filetype`, l'entrée ne dit pas son genre ; quand elle le
        // dit, c'est celui de l'inode.
        if let Some(kind) = kind {
            assert_eq!(kind, inode.kind, "{path:?}");
        }
        assert_eq!(fs.lookup(dir, &name, &mut budget()), Ok(ino));
        let meta = std::fs::symlink_metadata(path).unwrap();
        count += 1;
        if meta.is_dir() {
            assert_eq!(inode.kind, FileType::Directory);
            count += compare(fs, &inode, path);
        } else if meta.is_symlink() {
            assert_eq!(inode.kind, FileType::Symlink);
            let mut target = [0u8; 4096];
            let n = fs.read_link(&inode, &mut target, &mut budget()).unwrap();
            assert_eq!(
                &target[..n],
                std::fs::read_link(path).unwrap().as_os_str().as_bytes()
            );
            assert_eq!(
                fs.read_at(&inode, 0, &mut target, &mut budget()),
                Err(Error::NotAFile)
            );
        } else {
            assert_eq!(inode.kind, FileType::Regular);
            assert_eq!(inode.size, meta.len(), "{path:?}");
            assert_eq!(inode.mtime, 1_797_163_200, "{path:?}");
            assert!(
                read_all(fs, &inode) == std::fs::read(path).unwrap(),
                "{path:?}"
            );
        }
    }
    count
}

#[test]
fn every_image_reads_back_as_its_source_tree() {
    let tree = images().join("arbre");
    for name in IMAGES {
        let bytes = image(name);
        let fs = mount(&bytes, &[]).unwrap_or_else(|e| panic!("{name} : {e:?}"));
        let root = fs.inode(ROOT_INODE, &mut budget()).unwrap();
        assert_eq!(root.kind, FileType::Directory);
        // 11 objets à la racine, 3 sous `dossier`, 400 sous `grand`.
        assert_eq!(compare(&fs, &root, &tree), 11 + 3 + 400, "{name}");
        let bare = ["sanssomme", "enligne-nue", "vaste"].contains(&name);
        assert_eq!(fs.checksums(), !bare, "{name}");
    }
    assert_eq!(mount(&image("defaut"), &[]).unwrap().block_size(), 4096);
    assert_eq!(mount(&image("petit"), &[]).unwrap().block_size(), 1024);
    assert_eq!(
        mount(&image("sansjournal"), &[]).unwrap().block_size(),
        2048
    );
}

fn open<'a>(fs: &Ext4<Disk<'a>>, path: &str) -> Inode {
    let mut inode = fs.inode(ROOT_INODE, &mut budget()).unwrap();
    for name in path.split('/') {
        let ino = fs.lookup(&inode, name.as_bytes(), &mut budget()).unwrap();
        inode = fs.inode(ino, &mut budget()).unwrap();
    }
    inode
}

#[test]
fn a_hole_reads_as_zeros_and_reads_stop_at_the_end() {
    for name in IMAGES {
        let bytes = image(name);
        let fs = mount(&bytes, &[]).unwrap();
        let sparse = open(&fs, "creux.bin");
        assert_eq!(sparse.size, (1 << 20) + 3);
        let mut buf = [0xEEu8; 64];
        assert_eq!(fs.read_at(&sparse, 0, &mut buf, &mut budget()), Ok(64));
        assert_eq!(&buf[..5], b"debut");
        assert!(buf[5..].iter().all(|&b| b == 0));
        buf.fill(0xEE);
        assert_eq!(
            fs.read_at(&sparse, 500_000, &mut buf, &mut budget()),
            Ok(64)
        );
        assert_eq!(buf, [0; 64]);
        buf.fill(0xEE);
        assert_eq!(
            fs.read_at(&sparse, (1 << 20) - 2, &mut buf, &mut budget()),
            Ok(5)
        );
        assert_eq!(&buf[..5], b"\0\0fin");
        assert_eq!(
            fs.read_at(&sparse, (1 << 20) + 3, &mut buf, &mut budget()),
            Ok(0)
        );
        assert_eq!(
            fs.read_at(&sparse, u64::MAX, &mut buf, &mut budget()),
            Ok(0)
        );
        // Un fichier vide, et un dossier qui n'est pas un fichier.
        assert_eq!(
            fs.read_at(&open(&fs, "vide"), 0, &mut buf, &mut budget()),
            Ok(0)
        );
        let dir = open(&fs, "dossier");
        assert_eq!(
            fs.read_at(&dir, 0, &mut buf, &mut budget()),
            Err(Error::NotAFile)
        );
        assert_eq!(
            fs.read_link(&dir, &mut buf, &mut budget()),
            Err(Error::NotALink)
        );
        let file = open(&fs, "bonjour.txt");
        assert_eq!(
            fs.lookup(&file, b"x", &mut budget()),
            Err(Error::NotADirectory)
        );
        assert_eq!(
            fs.lookup(&dir, b"absent", &mut budget()),
            Err(Error::NotFound)
        );
        // Cible d'un lien plus longue que le tampon.
        let long = open(&fs, "lien-long");
        assert_eq!(long.size, 105);
        assert_eq!(
            fs.read_link(&long, &mut [0u8; 104], &mut budget()),
            Err(Error::TooLarge)
        );
        assert_eq!(fs.read_link(&long, &mut [0u8; 105], &mut budget()), Ok(105));
    }
}

#[test]
fn the_listing_walks_a_directory_in_byte_order() {
    let bytes = image("defaut");
    let fs = mount(&bytes, &[]).unwrap();
    let dir = open(&fs, "grand");
    let mut after = Vec::new();
    let mut names = Vec::new();
    while let Some((_, name)) = fs
        .next_after(&dir, &after, &|_| true, &mut budget())
        .unwrap()
    {
        names.push(String::from_utf8(name.clone()).unwrap());
        after = name;
    }
    let expected: Vec<String> = (0..400).map(|i| format!("fichier-{i:03}.txt")).collect();
    assert_eq!(names, expected);
    // Le filtre écarte, la suite vient quand même.
    let odd = |name: &[u8]| name[10] % 2 == 1;
    let (_, first) = fs
        .next_after(&dir, b"", &odd, &mut budget())
        .unwrap()
        .unwrap();
    assert_eq!(first, b"fichier-001.txt");
    let sub = open(&fs, "dossier");
    let valid = |name: &[u8]| std::str::from_utf8(name).is_ok();
    let (_, only) = fs
        .next_after(&sub, b"", &valid, &mut budget())
        .unwrap()
        .unwrap();
    assert_eq!(only, b"sous");
    assert_eq!(
        fs.next_after(&sub, b"sous", &valid, &mut budget()),
        Ok(None)
    );
    assert!(
        fs.next_after(&sub, b"sous", &|_| true, &mut budget())
            .unwrap()
            .is_some()
    );
}

#[test]
fn inodes_out_of_the_table_do_not_exist() {
    let bytes = image("defaut");
    let fs = mount(&bytes, &[]).unwrap();
    assert_eq!(fs.inode(0, &mut budget()), Err(Error::NotFound));
    assert_eq!(fs.inode(u32::MAX, &mut budget()), Err(Error::NotFound));
    // Un inode libre de la table.
    let free = (12..4096)
        .find(|&ino| fs.inode(ino, &mut budget()) == Err(Error::NotFound))
        .expect("un inode libre");
    assert!(free > 12);
}

#[test]
fn work_is_bounded_by_the_budget() {
    let bytes = image("defaut");
    let fs = mount(&bytes, &[]).unwrap();
    assert_eq!(
        fs.inode(ROOT_INODE, &mut Budget::new(1)),
        Err(Error::WorkLimit)
    );
    let dir = open(&fs, "grand");
    assert_eq!(
        fs.lookup(&dir, b"fichier-399.txt", &mut Budget::new(1)),
        Err(Error::WorkLimit)
    );
    let big = open(&fs, "gros.bin");
    let mut buf = vec![0u8; 300_000];
    assert_eq!(
        fs.read_at(&big, 0, &mut buf, &mut Budget::new(10)),
        Err(Error::WorkLimit)
    );
    let mut enough = Budget::new(80);
    assert_eq!(fs.read_at(&big, 0, &mut buf, &mut enough), Ok(300_000));
    assert!(enough.used() >= 74, "{}", enough.used());
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// Les octets qui posent `value` au mot de 32 bits de l'octet `at`.
fn word(at: usize, value: u32) -> Vec<(usize, u8)> {
    value
        .to_le_bytes()
        .iter()
        .enumerate()
        .map(|(i, b)| (at + i, *b))
        .collect()
}

const SB: usize = 1024;

#[test]
fn a_volume_that_needs_its_journal_is_refused() {
    // Sans sommes : le drapeau seul change.
    let bytes = image("sanssomme");
    let incompat = le32(&bytes, SB + 0x60);
    assert_eq!(incompat & 4, 0);
    assert_eq!(
        mount(&bytes, &word(SB + 0x60, incompat | 4)).err(),
        Some(Error::NeedsRecovery)
    );
}

#[test]
fn unknown_features_are_refused_by_name() {
    let bytes = image("sanssomme");
    let incompat = le32(&bytes, SB + 0x60);
    assert_eq!(incompat & !INCOMPAT_SUPPORTED, 0);
    // filetype, recover, extents, 64bit, flex_bg, csum_seed, inline_data.
    assert_eq!(INCOMPAT_SUPPORTED, 0xA2C6);
    // Chaque bit incompatible inconnu, un à un : compression, journal
    // externe, meta_bg, MMP, chiffrement, casefold…
    for bit in 0..32 {
        let flag = 1u32 << bit;
        if INCOMPAT_SUPPORTED & flag != 0 {
            continue;
        }
        assert_eq!(
            mount(&bytes, &word(SB + 0x60, incompat | flag)).err(),
            Some(Error::Unsupported(Unsupported::Features(flag))),
            "bit {bit}"
        );
    }
    // Une fonctionnalité inconnue passe avant le journal à rejouer.
    assert_eq!(
        mount(&bytes, &word(SB + 0x60, incompat | 4 | 0x10)).err(),
        Some(Error::Unsupported(Unsupported::Features(0x10)))
    );
    // Une fonctionnalité « lecture seule compatible » inconnue ne gêne pas
    // un lecteur.
    let ro = le32(&bytes, SB + 0x64);
    assert!(mount(&bytes, &word(SB + 0x64, ro | 1 << 30)).is_ok());
    // Blocs de 8 Kio et plus.
    assert_eq!(
        mount(&bytes, &word(SB + 0x18, 3)).err(),
        Some(Error::Unsupported(Unsupported::BlockSize))
    );
}

#[test]
fn what_is_not_ext4_says_so() {
    let bytes = image("sanssomme");
    assert_eq!(mount(&bytes, &[(SB + 0x38, 0)]).err(), Some(Error::NotExt4));
    assert_eq!(mount(&vec![0u8; 8192], &[]).err(), Some(Error::NotExt4));
    let disk = Disk {
        bytes: &bytes,
        patches: Vec::new(),
    };
    assert_eq!(Ext4::mount(disk, 0, 2047).err(), Some(Error::NotExt4));
    let disk = Disk {
        bytes: &bytes,
        patches: Vec::new(),
    };
    assert_eq!(
        Ext4::mount(disk, u64::MAX - 100, 1 << 20).err(),
        Some(Error::NotExt4)
    );
    // Hors du périphérique.
    let disk = Disk {
        bytes: &bytes,
        patches: Vec::new(),
    };
    assert_eq!(Ext4::mount(disk, 1 << 40, 1 << 20).err(), Some(Error::Io));
}

#[test]
fn the_geometry_of_the_superblock_is_checked() {
    let bytes = image("sanssomme");
    let bad = |at: usize, value: u32| mount(&bytes, &word(SB + at, value)).err();
    let geometry = Some(Error::Corrupted("superblock geometry"));
    // Plus de blocs que le périphérique ; groupes ou inodes par groupe nuls
    // ou au-delà d'un bloc de bits ; premier bloc hors du volume.
    assert_eq!(bad(0x04, 4097), geometry);
    assert_eq!(bad(0x20, 0), geometry);
    assert_eq!(bad(0x20, 32769), geometry);
    assert_eq!(bad(0x28, 0), geometry);
    assert_eq!(bad(0x28, 32769), geometry);
    assert_eq!(bad(0x14, 4096), geometry);
    assert_eq!(
        bad(0x00, 5),
        Some(Error::Corrupted("superblock inode count"))
    );
    let sizes = Some(Error::Corrupted("superblock sizes"));
    assert_eq!(
        mount(&bytes, &[(SB + 0x58, 0), (SB + 0x59, 0)]).err(),
        sizes
    );
    assert_eq!(
        mount(&bytes, &[(SB + 0x58, 64), (SB + 0x59, 0)]).err(),
        sizes
    );
    assert_eq!(
        mount(&bytes, &[(SB + 0x58, 200), (SB + 0x59, 0)]).err(),
        sizes
    );
    assert_eq!(
        mount(&bytes, &[(SB + 0x58, 0), (SB + 0x59, 0x20)]).err(),
        sizes
    );
    // Un volume sur une partition : le même, décalé.
    let mut shifted = vec![0u8; 12288];
    shifted.extend_from_slice(&bytes);
    let disk = Disk {
        bytes: &shifted,
        patches: Vec::new(),
    };
    let fs = Ext4::mount(disk, 12288, bytes.len() as u64).unwrap();
    let root = fs.inode(ROOT_INODE, &mut budget()).unwrap();
    assert!(fs.lookup(&root, b"bonjour.txt", &mut budget()).is_ok());
    // Annoncé plus court que le volume : refusé.
    let disk = Disk {
        bytes: &shifted,
        patches: Vec::new(),
    };
    assert_eq!(
        Ext4::mount(disk, 12288, bytes.len() as u64 - 1).err(),
        geometry
    );
}

/// Parcourt tout le volume ; rend la première erreur.
fn walk(fs: &Ext4<Disk<'_>>, ino: u32, depth: u32, budget: &mut Budget) -> Result<u64, Error> {
    let inode = fs.inode(ino, budget)?;
    let mut total = 1;
    match inode.kind {
        FileType::Directory if depth < 6 => {
            let mut children = Vec::new();
            fs.for_each(&inode, budget, &mut |entry| {
                children.push(entry.ino);
                children.len() < 2000
            })?;
            for child in children {
                total += walk(fs, child, depth + 1, budget)?;
            }
        }
        FileType::Regular => {
            let mut buf = [0u8; 8192];
            let mut at = 0;
            while at < inode.size.min(1 << 22) {
                let n = fs.read_at(&inode, at, &mut buf, budget)?;
                if n == 0 {
                    break;
                }
                at += n as u64;
            }
        }
        FileType::Symlink => {
            let mut buf = [0u8; 4096];
            fs.read_link(&inode, &mut buf, budget)?;
        }
        _ => {}
    }
    Ok(total)
}

#[test]
fn each_checksum_catches_a_flipped_byte() {
    let bytes = image("defaut");
    let clean = mount(&bytes, &[]).unwrap();
    assert_eq!(walk(&clean, ROOT_INODE, 0, &mut budget()), Ok(416));
    assert_eq!(
        mount(&bytes, &[(SB + 0x10, bytes[SB + 0x10] ^ 1)]).err(),
        Some(Error::Corrupted("superblock checksum"))
    );
    // Un octet retourné dans chaque bloc des métadonnées (les 600 premiers
    // Kio de ce petit volume) : jamais de panique, et chaque somme parle au
    // moins une fois.
    let mut seen = BTreeMap::new();
    for block in 1..150 {
        for offset in [0x08usize, 0x1E, 0x29, 0x104, 0x3F5, 0x804, 0xFFA] {
            let at = block * 4096 + offset;
            let fs = mount(&bytes, &[(at, bytes[at] ^ 0x40)]).unwrap();
            if let Err(Error::Corrupted(what)) = walk(&fs, ROOT_INODE, 0, &mut budget()) {
                *seen.entry(what).or_insert(0u32) += 1;
            }
        }
    }
    for what in [
        "group descriptor checksum",
        "inode checksum",
        "directory block checksum",
    ] {
        assert!(seen.contains_key(what), "{what} jamais vue : {seen:?}");
    }
}

#[test]
fn a_mangled_volume_never_panics_and_stays_within_its_budget() {
    // Sans sommes, pour que les mutations atteignent les analyseurs ; avec
    // données en ligne ; à petits blocs.
    for (name, seed) in [
        ("sanssomme", 1u64),
        ("enligne", 2),
        ("petit", 3),
        ("defaut", 4),
    ] {
        let bytes = image(name);
        let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15 ^ seed);
        let (mut mounted, mut refused, mut limited) = (0, 0, 0);
        for _ in 0..1500 {
            let mut patches = Vec::new();
            for _ in 0..1 + rng.next_u64() % 6 {
                // Superbloc, descripteurs, tables d'inodes, dossiers : le
                // début du volume.
                let at = (rng.next_u64() % (700 << 10)) as usize;
                let value = match rng.next_u64() % 4 {
                    0 => 0,
                    1 => 0xFF,
                    2 => bytes[at] ^ (1 << (rng.next_u64() % 8)),
                    _ => rng.next_u64() as u8,
                };
                patches.push((at, value));
            }
            let Ok(fs) = mount(&bytes, &patches) else {
                refused += 1;
                continue;
            };
            mounted += 1;
            let mut budget = Budget::new(20_000);
            if walk(&fs, ROOT_INODE, 0, &mut budget) == Err(Error::WorkLimit) {
                limited += 1;
            }
            assert!(budget.used() <= 20_000);
        }
        assert!(
            mounted > 500,
            "{name} : {mounted} montés, {refused} refusés"
        );
        let _ = limited;
    }
}

// ---------------------------------------------------------------------
// Champs abîmés un à un, sur des volumes sans sommes : chaque borne des
// analyseurs est tenue par un essai (campagne de mutations).

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn half(at: usize, value: u16) -> Vec<(usize, u8)> {
    vec![(at, value as u8), (at + 1, (value >> 8) as u8)]
}

fn block_size(bytes: &[u8]) -> usize {
    1024 << le32(bytes, SB + 0x18)
}

/// Octet où commence l'inode `ino` dans l'image.
fn inode_offset(bytes: &[u8], ino: u32) -> usize {
    let bs = block_size(bytes);
    let per_group = le32(bytes, SB + 0x28);
    let inode_size = le16(bytes, SB + 0x58) as usize;
    let wide = le32(bytes, SB + 0x60) & 0x80 != 0;
    let desc = if wide {
        le16(bytes, SB + 0xFE) as usize
    } else {
        32
    };
    let first = le32(bytes, SB + 0x14) as usize;
    let (group, slot) = (
        ((ino - 1) / per_group) as usize,
        ((ino - 1) % per_group) as usize,
    );
    let table = le32(bytes, (first + 1) * bs + group * desc + 8) as usize;
    table * bs + slot * inode_size
}

/// L'inode du chemin `path` et l'octet où il commence.
fn locate(bytes: &[u8], path: &str) -> (Inode, usize) {
    let fs = mount(bytes, &[]).unwrap();
    let inode = open(&fs, path);
    let at = inode_offset(bytes, inode.ino);
    (inode, at)
}

/// Lit le fichier `path` du volume abîmé par `patches`.
fn read_patched(bytes: &[u8], path: &str, patches: &[(usize, u8)]) -> Result<Vec<u8>, Error> {
    let fs = mount(bytes, patches)?;
    let mut inode = fs.inode(ROOT_INODE, &mut budget())?;
    for name in path.split('/') {
        let ino = fs.lookup(&inode, name.as_bytes(), &mut budget())?;
        inode = fs.inode(ino, &mut budget())?;
    }
    let mut out = vec![0u8; usize::try_from(inode.size).unwrap().min(1 << 20)];
    let n = fs.read_at(&inode, 0, &mut out, &mut budget())?;
    out.truncate(n);
    Ok(out)
}

/// Racine de l'arbre d'étendues dans l'inode : en-tête de 12 octets, puis
/// la première étendue (bloc logique, longueur, début haut, début bas).
const I_BLOCK: usize = 0x28;
const FIRST_EXTENT: usize = I_BLOCK + 12;

#[test]
fn the_variants_are_what_their_names_say() {
    let feature = |name: &str, bit: u32| le32(&image(name), SB + 0x60) & bit != 0;
    let checksums = |name: &str| le32(&image(name), SB + 0x64) & 0x400 != 0;
    // Graine de somme rangée (défaut de mke2fs) ou calculée.
    assert!(feature("defaut", 0x2000) && checksums("defaut"));
    assert!(!feature("petit", 0x2000) && checksums("petit"));
    assert!(!feature("sansjournal", 0x2));
    assert!(feature("vaste", 0x80) && !checksums("vaste"));
    assert!(feature("enligne-nue", 0x8000) && !checksums("enligne-nue"));
    assert!(le32(&image("vaste"), SB + 0x04) > 32768 + 2);
    for name in IMAGES {
        let bytes = image(name);
        let fs = mount(&bytes, &[]).unwrap();
        assert_eq!(fs.checksums(), checksums(name), "{name}");
        assert_eq!(
            fs.uuid(),
            [
                0x5a, 0x5a, 0x5a, 0x5a, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0xe4, 0xe4
            ],
            "{name}"
        );
        // Le genre d'une entrée n'est rendu que si le volume le range.
        let root = fs.inode(ROOT_INODE, &mut budget()).unwrap();
        let kinds = list(&fs, &root);
        assert!(!kinds.contains_key(b".".as_slice()), "{name}");
        assert!(!kinds.contains_key(b"..".as_slice()), "{name}");
        let (_, kind) = kinds[b"bonjour.txt".as_slice()];
        if name == "sansjournal" {
            assert!(kinds.values().all(|(_, kind)| kind.is_none()));
        } else {
            assert_eq!(kind, Some(FileType::Regular), "{name}");
            assert_eq!(kinds[b"dossier".as_slice()].1, Some(FileType::Directory));
            assert_eq!(kinds[b"lien".as_slice()].1, Some(FileType::Symlink));
        }
    }
}

#[test]
fn the_sizes_of_a_64_bit_volume_are_checked() {
    let bytes = image("vaste");
    let sizes = Some(Error::Corrupted("superblock sizes"));
    // Descripteur : une puissance de deux, de 64 à 1 024 octets.
    for size in [32u16, 96, 2048] {
        assert_eq!(mount(&bytes, &half(SB + 0xFE, size)).err(), sizes, "{size}");
    }
    assert!(mount(&bytes, &half(SB + 0xFE, 64)).is_ok());
    // La moitié haute du nombre de blocs compte.
    assert_eq!(
        mount(&bytes, &word(SB + 0x150, 1)).err(),
        Some(Error::Corrupted("superblock geometry"))
    );
    // Autant d'inodes par groupe qu'un bloc a de bits : la borne est permise.
    let small = image("sanssomme");
    let mut full = word(SB + 0x28, 32768);
    full.extend(word(SB, 32768));
    assert!(mount(&small, &full).is_ok());
}

#[test]
fn the_high_half_of_a_file_size_counts() {
    let bytes = image("vaste");
    let (inode, at) = locate(&bytes, "bonjour.txt");
    assert_eq!(inode.size, 13);
    let fs = mount(&bytes, &word(at + 0x6C, 1)).unwrap();
    let grown = fs.inode(inode.ino, &mut budget()).unwrap();
    assert_eq!(grown.size, 13 + (1 << 32));
}

#[test]
fn each_bound_of_an_extent_tree_is_held() {
    let bytes = image("vaste");
    let (inode, at) = locate(&bytes, "bonjour.txt");
    let blocks = le32(&bytes, SB + 0x04);
    let good = read_patched(&bytes, "bonjour.txt", &[]).unwrap();
    assert_eq!(good, b"bonjour ext4\n");
    // Une étendue, à la racine, d'un bloc.
    assert_eq!(le16(&bytes, at + I_BLOCK), 0xF30A);
    assert_eq!(
        (
            le16(&bytes, at + I_BLOCK + 2),
            le16(&bytes, at + I_BLOCK + 6)
        ),
        (1, 0)
    );
    assert_eq!(le16(&bytes, at + FIRST_EXTENT + 4), 1);
    let read = |patches: &[(usize, u8)]| read_patched(&bytes, "bonjour.txt", patches);

    // Sans le drapeau des étendues : blocs indirects, non lus.
    let flags = le32(&bytes, at + 0x20);
    assert_ne!(flags & 0x8_0000, 0);
    assert_eq!(
        read(&word(at + 0x20, flags & !0x8_0000)),
        Err(Error::Unsupported(Unsupported::BlockMapped))
    );
    // Plus d'entrées annoncées que la racine n'en loge (4).
    assert_eq!(
        read(&half(at + I_BLOCK + 4, 5)),
        Err(Error::Corrupted("extent node"))
    );
    assert!(read(&half(at + I_BLOCK + 4, 4)).is_ok());
    // Plus d'entrées que la capacité annoncée ; une étendue vide.
    assert_eq!(
        read(&half(at + I_BLOCK + 4, 0)),
        Err(Error::Corrupted("extent node"))
    );
    assert_eq!(
        read(&half(at + FIRST_EXTENT + 4, 0)),
        Err(Error::Corrupted("extent out of the volume"))
    );
    // Profondeur 5 : permise (la descente échoue plus loin, ces octets
    // n'étant pas un index).
    let deep = read(&half(at + I_BLOCK + 6, 5));
    assert!(deep.is_err());
    assert_ne!(deep, Err(Error::Corrupted("extent tree depth")));
    // Profondeur au-delà de 5.
    assert_eq!(
        read(&half(at + I_BLOCK + 6, 6)),
        Err(Error::Corrupted("extent tree depth"))
    );
    // Étendue jamais écrite (longueur + 32 768) : des zéros.
    assert_eq!(
        read(&half(at + FIRST_EXTENT + 4, 0x8001)),
        Ok(vec![0u8; 13])
    );
    // 32 768 blocs tout juste : la plus longue étendue écrite, pas une
    // étendue jamais écrite de longueur nulle. Posée au bloc 1, elle rend
    // le début du superbloc.
    let mut longest = half(at + FIRST_EXTENT + 4, 0x8000);
    longest.extend(half(at + FIRST_EXTENT + 6, 0));
    longest.extend(word(at + FIRST_EXTENT + 8, 1));
    assert_eq!(read(&longest), Ok(bytes[1024..1037].to_vec()));
    // Une étendue qui finit avec le volume est dedans ; un bloc plus loin,
    // dehors.
    let mut last = half(at + FIRST_EXTENT + 6, 0);
    last.extend(word(at + FIRST_EXTENT + 8, blocks - 1));
    let end = (blocks as usize - 1) * 1024;
    assert_eq!(read(&last), Ok(bytes[end..end + 13].to_vec()));
    let mut beyond = half(at + FIRST_EXTENT + 6, 0);
    beyond.extend(word(at + FIRST_EXTENT + 8, blocks));
    assert_eq!(
        read(&beyond),
        Err(Error::Corrupted("extent out of the volume"))
    );
    let _ = inode;
}

#[test]
fn a_short_link_is_in_the_inode_only_when_nothing_says_otherwise() {
    let bytes = image("vaste");
    let (inode, at) = locate(&bytes, "lien");
    assert_eq!(inode.size, 11);
    let target = |patches: &[(usize, u8)]| {
        let fs = mount(&bytes, patches)?;
        let link = fs.inode(inode.ino, &mut budget())?;
        let mut buf = [0u8; 128];
        let n = fs.read_link(&link, &mut buf, &mut budget())?;
        Ok::<_, Error>(buf[..n].to_vec())
    };
    assert_eq!(target(&[]), Ok(b"bonjour.txt".to_vec()));
    // Le drapeau des étendues posé : la cible est cherchée dans un arbre,
    // que ces octets ne sont pas.
    let flags = le32(&bytes, at + 0x20);
    assert_eq!(flags & 0x1008_0000, 0);
    assert_eq!(
        target(&word(at + 0x20, flags | 0x8_0000)),
        Err(Error::Corrupted("extent node"))
    );
    // 59 octets au plus tiennent dans l'inode ; 60, non.
    assert!(target(&word(at + 0x04, 59)).is_ok());
    assert_eq!(
        target(&word(at + 0x04, 60)),
        Err(Error::Unsupported(Unsupported::BlockMapped))
    );
}

/// Les entrées du premier bloc du dossier racine : (décalage dans l'image,
/// longueur de l'enregistrement, longueur du nom).
fn root_records(bytes: &[u8]) -> Vec<(usize, usize, usize)> {
    let at = inode_offset(bytes, ROOT_INODE);
    let bs = block_size(bytes);
    let block = le32(bytes, at + FIRST_EXTENT + 8) as usize * bs;
    let mut records = Vec::new();
    let mut offset = 0;
    while offset < bs {
        let record = le16(bytes, block + offset + 4) as usize;
        records.push((block + offset, record, bytes[block + offset + 6] as usize));
        offset += record;
    }
    assert_eq!(offset, bs);
    records
}

#[test]
fn each_bound_of_a_directory_entry_is_held() {
    let bytes = image("vaste");
    let names = |patches: &[(usize, u8)]| {
        let fs = mount(&bytes, patches)?;
        let root = fs.inode(ROOT_INODE, &mut budget())?;
        let mut names = Vec::new();
        fs.for_each(&root, &mut budget(), &mut |entry| {
            names.push(entry.name.to_vec());
            true
        })?;
        Ok::<_, Error>(names)
    };
    let good = names(&[]).unwrap();
    assert!(good.contains(&b"bonjour.txt".to_vec()));
    let records = root_records(&bytes);
    let &(last, record, name_len) = records.last().unwrap();
    // La dernière entrée porte le reste du bloc.
    assert!(record >= 8 + name_len + 3 + 8);
    let bad = Err(Error::Corrupted("directory entry"));

    // Une entrée vide de 8 octets, la plus courte permise, à la fin : le
    // dossier se lit comme avant.
    let mut split = half(last + 4, (record - 8) as u16);
    let empty = last + record - 8;
    split.extend(word(empty, 0));
    split.extend(half(empty + 4, 8));
    split.extend([(empty + 6, 0), (empty + 7, 0)]);
    assert_eq!(names(&split).as_ref(), Ok(&good));
    // Moins de 8 octets : refusé.
    let mut short = split.clone();
    short.extend(half(empty + 4, 4));
    assert_eq!(names(&short), bad);
    // Longueur qui n'est pas un multiple de 4, même si elle tient.
    assert_eq!(names(&half(last + 4, (record - 2) as u16)), bad);
    // Enregistrement qui sort du bloc.
    assert_eq!(names(&half(last + 4, (record + 4) as u16)), bad);
    // Nom plus long que son enregistrement.
    let &(first, first_record, _) = records.first().unwrap();
    assert_eq!(names(&[(first + 6, (first_record - 7) as u8)]), bad);
}

#[test]
fn each_bound_of_inline_data_is_held() {
    let bytes = image("enligne-nue");
    let (inode, at) = locate(&bytes, "moyen.txt");
    assert_eq!(inode.size, 100);
    let expected: Vec<u8> = (0..100u32).map(|i| ((i * 7) % 251) as u8).collect();
    let read = |patches: &[(usize, u8)]| read_patched(&bytes, "moyen.txt", patches);
    assert_eq!(read(&[]).as_ref(), Ok(&expected));
    // Données en ligne : 60 octets dans l'inode, la suite dans l'attribut
    // `system.data`, premier de la zone qui suit le corps de l'inode.
    assert_ne!(le32(&bytes, at + 0x20) & 0x1000_0000, 0);
    let extra = le16(&bytes, at + 0x80) as usize;
    let area = at + 128 + extra;
    assert_eq!(le32(&bytes, area), 0xEA02_0000);
    let entry = area + 4;
    assert_eq!((bytes[entry], bytes[entry + 1]), (4, 7));
    assert_eq!(&bytes[entry + 16..entry + 20], b"data");
    let mut head = expected[..60].to_vec();
    head.resize(100, 0);

    // Pas de zone d'attributs (le corps prend tout l'inode) : seul le
    // début existe, la suite se lit comme des zéros.
    assert_eq!(read(&half(at + 0x80, 128)).as_ref(), Ok(&head));
    // Un corps plus grand que l'inode.
    assert_eq!(
        read(&half(at + 0x80, 132)),
        Err(Error::Corrupted("inode extra size"))
    );
    // L'attribut porte un autre nom : pas de suite.
    assert_eq!(read(&[(entry + 19, b'o')]).as_ref(), Ok(&head));
    // Un autre index de nom : pas de suite non plus.
    assert_eq!(read(&[(entry + 1, 1)]).as_ref(), Ok(&head));
    // La valeur sort de la zone.
    assert_eq!(
        read(&half(entry + 2, 0x0101)),
        Err(Error::Corrupted("inline data"))
    );
    assert_eq!(
        read(&word(entry + 8, 4096)),
        Err(Error::Corrupted("inline data"))
    );
    // Sans la signature des attributs, la zone n'est pas lue.
    assert_eq!(read(&word(area, 0)).as_ref(), Ok(&head));
    // Une entrée nulle finit la liste : ce qui la suit n'est pas lu.
    let offset = le16(&bytes, entry + 2) as usize;
    assert!(offset >= 52, "valeur à {offset}");
    let header = bytes[entry..entry + 20].to_vec();
    let mut hidden: Vec<(usize, u8)> = (0..20).map(|i| (entry + i, 0)).collect();
    hidden.extend(header.iter().enumerate().map(|(i, b)| (entry + 32 + i, *b)));
    assert_eq!(read(&hidden).as_ref(), Ok(&head));
    // Derrière un autre attribut, au nom d'un octet : l'entrée suivante
    // est à 20 octets (en-tête et nom arrondis à 4), et c'est la bonne.
    let mut second = vec![(entry, 1), (entry + 1, 1)];
    second.extend(header.iter().enumerate().map(|(i, b)| (entry + 20 + i, *b)));
    assert_eq!(read(&second).as_ref(), Ok(&expected));
    // Le nom sort de la zone.
    assert_eq!(
        read(&[(entry, 255), (entry + 19, b'o')]),
        Err(Error::Corrupted("inline attribute name"))
    );
}

#[test]
fn attributes_of_a_file_without_inline_data_are_not_read() {
    let bytes = image("vaste");
    let (_, at) = locate(&bytes, "bonjour.txt");
    let area = at + 128 + le16(&bytes, at + 0x80) as usize;
    // Un attribut `system.data` impossible, dans un inode qui n'a pas le
    // drapeau des données en ligne : il ne compte pas.
    let mut patches = word(area, 0xEA02_0000);
    patches.extend([
        (area + 4, 4),
        (area + 5, 7),
        (area + 6, 0xFF),
        (area + 7, 0xFF),
    ]);
    patches.extend(b"data".iter().enumerate().map(|(i, b)| (area + 20 + i, *b)));
    assert_eq!(
        read_patched(&bytes, "bonjour.txt", &patches),
        Ok(b"bonjour ext4\n".to_vec())
    );
}

#[test]
fn the_last_bounds_of_the_volume_and_of_the_inode_table_are_held() {
    let bytes = image("sanssomme");
    // 2 048 octets suffisent à lire le superbloc, qui annonce bien plus.
    let disk = Disk {
        bytes: &bytes,
        patches: Vec::new(),
    };
    assert_eq!(
        Ext4::mount(disk, 0, 2048).err(),
        Some(Error::Corrupted("superblock geometry"))
    );
    // Le dernier inode de la table existe ; le suivant, non.
    let inodes = le32(&bytes, SB);
    let (_, from) = locate(&bytes, "bonjour.txt");
    let to = inode_offset(&bytes, inodes);
    let size = le16(&bytes, SB + 0x58) as usize;
    let copy: Vec<(usize, u8)> = (0..size).map(|i| (to + i, bytes[from + i])).collect();
    let fs = mount(&bytes, &copy).unwrap();
    let last = fs.inode(inodes, &mut budget()).unwrap();
    assert_eq!((last.kind, last.size), (FileType::Regular, 13));
    assert_eq!(
        fs.inode(inodes + 1, &mut budget()).err(),
        Some(Error::NotFound)
    );
    assert_eq!(fs.inode(0, &mut budget()).err(), Some(Error::NotFound));
    assert_eq!(
        mount(&bytes, &[])
            .unwrap()
            .inode(inodes, &mut budget())
            .err(),
        Some(Error::NotFound)
    );
    // Une table d'inodes annoncée hors du volume.
    let table = (le32(&bytes, SB + 0x14) as usize + 1) * block_size(&bytes) + 8;
    let blocks = le32(&bytes, SB + 0x04);
    let outside = match mount(&bytes, &word(table, blocks)) {
        Ok(fs) => fs.inode(ROOT_INODE, &mut budget()).err(),
        Err(error) => Some(error),
    };
    assert_eq!(outside, Some(Error::Corrupted("block out of the volume")));
}

/// Premier bloc de données du dossier racine, en octets dans l'image.
fn root_block(bytes: &[u8]) -> usize {
    let at = inode_offset(bytes, ROOT_INODE);
    le32(bytes, at + FIRST_EXTENT + 8) as usize * block_size(bytes)
}

#[test]
fn a_directory_block_without_its_checksum_is_refused() {
    let bytes = image("defaut");
    let tail = root_block(&bytes) + 4096 - 12;
    assert_eq!(bytes[tail..tail + 8], [0, 0, 0, 0, 12, 0, 0, 0xDE]);
    let fs = mount(&bytes, &[(tail + 7, 0)]).unwrap();
    let root = fs.inode(ROOT_INODE, &mut budget()).unwrap();
    assert_eq!(
        fs.for_each(&root, &mut budget(), &mut |_| true).err(),
        Some(Error::Corrupted("directory block without checksum"))
    );
}

#[test]
fn a_name_given_twice_is_the_same_object_for_lookup_and_listing() {
    let bytes = image("vaste");
    let found = root_records(&bytes)
        .into_iter()
        .find(|&(at, _, len)| &bytes[at + 8..at + 8 + len] == b"moyen.txt");
    let (at, _, _) = found.expect("moyen.txt dans le premier bloc de la racine");
    // `moyen.txt` devient un second `creux.bin`.
    let twice: Vec<(usize, u8)> = b"creux.bin"
        .iter()
        .enumerate()
        .map(|(i, b)| (at + 8 + i, *b))
        .collect();
    let fs = mount(&bytes, &twice).unwrap();
    let root = fs.inode(ROOT_INODE, &mut budget()).unwrap();
    let mut inodes = Vec::new();
    fs.for_each(&root, &mut budget(), &mut |entry| {
        if entry.name == b"creux.bin" {
            inodes.push(entry.ino);
        }
        true
    })
    .unwrap();
    assert_eq!(inodes.len(), 2);
    assert_ne!(inodes[0], inodes[1]);
    // Le premier rencontré, pour l'un comme pour l'autre.
    assert_eq!(fs.lookup(&root, b"creux.bin", &mut budget()), Ok(inodes[0]));
    let next = fs
        .next_after(&root, b"bonjour.txt", &|_| true, &mut budget())
        .unwrap();
    assert_eq!(next, Some((inodes[0], b"creux.bin".to_vec())));
}

fn fragment(k: usize) -> Vec<u8> {
    (0..16384).map(|i| ((i * 13 + k) % 251 + 1) as u8).collect()
}

#[test]
fn a_fragmented_file_is_a_tree_read_with_one_descent_per_extent() {
    let bytes = image("vaste");
    let (inode, at) = locate(&bytes, "morcele.bin");
    assert_eq!(inode.size, 5 * 32768 + 16384);
    // Racine d'index : profondeur 1, six étendues dans une feuille.
    assert_eq!(le16(&bytes, at + I_BLOCK + 6), 1);
    let fs = mount(&bytes, &[]).unwrap();
    let mut buf = vec![0u8; 16384];
    // Seize blocs d'une même étendue : une descente et seize lectures.
    let mut enough = Budget::new(17);
    assert_eq!(
        fs.read_at(&inode, 2 * 32768, &mut buf, &mut enough),
        Ok(16384)
    );
    assert!(buf == fragment(2));
    let mut short = Budget::new(16);
    assert_eq!(
        fs.read_at(&inode, 2 * 32768, &mut buf, &mut short),
        Err(Error::WorkLimit)
    );
    // Le trou qui suit un morceau se lit comme des zéros, pas comme le
    // bloc voisin du disque.
    assert_eq!(
        fs.read_at(&inode, 16384, &mut buf, &mut budget()),
        Ok(16384)
    );
    assert!(buf.iter().all(|&b| b == 0));
}

#[test]
fn the_checksum_of_an_extent_block_is_verified() {
    let bytes = image("defaut");
    let (inode, at) = locate(&bytes, "morcele.bin");
    assert_eq!(le16(&bytes, at + I_BLOCK + 6), 1);
    let leaf = le32(&bytes, at + FIRST_EXTENT + 4) as usize * 4096;
    assert_eq!(le16(&bytes, leaf), 0xF30A);
    // Le début physique de la première étendue de la feuille.
    let spoiled = leaf + 12 + 8;
    let fs = mount(&bytes, &[(spoiled, bytes[spoiled] ^ 1)]).unwrap();
    let mut buf = [0u8; 64];
    assert_eq!(
        fs.read_at(&inode, 0, &mut buf, &mut budget()),
        Err(Error::Corrupted("extent block checksum"))
    );
}

/// La fabrication des images est sûre entre processus (0.21.3 : le `Once`
/// ci-dessus ne protège qu'un processus ; nextest, ou plusieurs binaires
/// d'essai, la demandent ensemble). Quatre fabrications lancées en même
/// temps sur un dossier neuf réussissent toutes, ne laissent qu'un
/// dossier fini et aucun dossier de travail, et l'image se monte ; refaites
/// (`--refaire`), elles remplacent l'ancienne fabrication d'un coup.
#[test]
#[cfg_attr(miri, ignore = "lance des processus de l'hôte")]
fn image_making_is_safe_across_processes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target");
    let dir = target.join(format!("ext4-images-course-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let runs: Vec<_> = (0..4)
        .map(|_| {
            std::process::Command::new(root.join("scripts/images-ext4.sh"))
                .arg(&dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for run in runs {
        let out = run.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(dir.join("pret").exists());
    // 0.21.4 : le dossier est un lien vers une fabrication de `mktemp -d`,
    // mis en place par renommage ; le verrou reste ; rien d'autre.
    let made = std::fs::read_link(&dir).expect("un lien vers la fabrication");
    let made = made.to_string_lossy().into_owned();
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    let siblings = |n: &str| -> Vec<String> {
        std::fs::read_dir(&target)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|e| e.starts_with(&format!("{n}.")))
            .collect()
    };
    let mut left = siblings(&name);
    left.sort();
    let mut expected = vec![made.clone(), format!("{name}.verrou")];
    expected.sort();
    assert_eq!(left, expected);
    let bytes = std::fs::read(dir.join("defaut.img")).unwrap();
    mount(&bytes, &[]).unwrap();
    // Refaites : un autre dossier, l'ancien gardé pour un lecteur qui
    // l'aurait résolu avant ; effacé au lancement suivant, sous le verrou.
    let run = |refaire: bool| {
        let mut c = std::process::Command::new(root.join("scripts/images-ext4.sh"));
        if refaire {
            c.arg("--refaire");
        }
        assert!(c.arg(&dir).output().unwrap().status.success());
    };
    run(true);
    let remade = std::fs::read_link(&dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_ne!(remade, made);
    assert!(
        target.join(&made).join("pret").exists(),
        "l'ancienne gardée"
    );
    run(false);
    let mut left = siblings(&name);
    left.sort();
    let mut expected = vec![remade.clone(), format!("{name}.verrou")];
    expected.sort();
    assert_eq!(left, expected);
    let _ = std::fs::remove_dir_all(target.join(&remade));
    let _ = std::fs::remove_file(&dir);
    let _ = std::fs::remove_file(target.join(format!("{name}.verrou")));
}
