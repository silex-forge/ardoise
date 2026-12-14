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

const IMAGES: [&str; 5] = ["defaut", "petit", "sanssomme", "enligne", "sansjournal"];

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
        assert_eq!(kind, Some(inode.kind), "{path:?}");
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
        // 9 objets à la racine, 3 sous `dossier`, 400 sous `grand`.
        assert_eq!(compare(&fs, &root, &tree), 9 + 3 + 400, "{name}");
        assert_eq!(fs.checksums(), name != "sanssomme", "{name}");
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
    assert_eq!(walk(&clean, ROOT_INODE, 0, &mut budget()), Ok(414));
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

/// Générateur déterministe (xorshift) : aucune dépendance.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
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
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed);
        let (mut mounted, mut refused, mut limited) = (0, 0, 0);
        for _ in 0..1500 {
            let mut patches = Vec::new();
            for _ in 0..1 + rng.next() % 6 {
                // Superbloc, descripteurs, tables d'inodes, dossiers : le
                // début du volume.
                let at = (rng.next() % (700 << 10)) as usize;
                let value = match rng.next() % 4 {
                    0 => 0,
                    1 => 0xFF,
                    2 => bytes[at] ^ (1 << (rng.next() % 8)),
                    _ => rng.next() as u8,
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
