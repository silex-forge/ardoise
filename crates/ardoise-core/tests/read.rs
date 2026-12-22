//! Construction d'image puis lecture vérifiée : aller-retour, dossiers,
//! chemins, montage, budget, corruption localisée, lecture concurrente.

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
use ardoise_format::{FormatError, OBJ_ROOT, ObjectKind, Superblock};
use common::*;

/// Taille du gros fichier : au-delà de 96 étendues de 16 blocs (arbre
/// d'étendues), réduite sous Miri.
fn big_len() -> usize {
    if cfg!(miri) {
        65536 + 5
    } else {
        97 * 65536 + 4097
    }
}

fn sample() -> (MemDevice, Vec<(String, Vec<u8>)>) {
    let files: Vec<(String, Vec<u8>)> = vec![
        ("vide".into(), vec![]),
        ("un".into(), vec![7]),
        ("ligne3072".into(), bytes(1, 3072)),
        ("etendue3073".into(), bytes(2, 3073)),
        ("d/sous/profond".into(), bytes(3, 65537)),
        ("d/été.txt".into(), "évidemment".as_bytes().to_vec()),
        ("gros".into(), bytes(4, big_len())),
    ];
    let mut spec: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_slice()))
        .collect();
    spec.push(("d/vide/", b""));
    let total = if cfg!(miri) { 128 } else { 4096 };
    (image(&spec, total), files)
}

#[test]
fn round_trip_every_file() {
    let (dev, files) = sample();
    let fs = Filesystem::mount(dev).unwrap();
    for (path, content) in &files {
        let (id, kind) = fs.resolve(path.as_bytes(), &mut budget()).unwrap();
        assert_eq!(kind, ObjectKind::File, "{path}");
        assert_eq!(&read_all(&fs, id), content, "{path}");
    }
    let (id, kind) = fs.resolve(b"d/vide", &mut budget()).unwrap();
    assert_eq!(kind, ObjectKind::Directory);
    assert!(fs.list(id, None, 10, &mut budget()).unwrap().is_empty());
    assert_eq!(fs.stat(id, &mut budget()).unwrap().size, 0);
}

#[test]
fn root_listing_is_sorted_by_bytes() {
    let (dev, _) = sample();
    let fs = Filesystem::mount(dev).unwrap();
    let names: Vec<Vec<u8>> = fs
        .list(OBJ_ROOT, None, 100, &mut budget())
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    let want: Vec<&[u8]> = vec![b"d", b"etendue3073", b"gros", b"ligne3072", b"un", b"vide"];
    assert_eq!(names, want);
    let st = fs.stat(OBJ_ROOT, &mut budget()).unwrap();
    assert_eq!(st.size, 6);
    assert_eq!(st.kind, ObjectKind::Directory);
}

/// Lectures à des positions choisies. Sous Miri (plafond de 300 s en
/// intégration continue), chaque lecture vérifie une étendue de 64 Kio :
/// on garde un fichier par forme (vide, en ligne, une étendue, deux
/// étendues) et les positions qui franchissent une frontière. Les formes
/// écartées restent couvertes sous Miri : `gros` et `d/été.txt` sont relus
/// en entier par `round_trip_every_file` ; les positions 1, 4 096, 65 536
/// et `len / 2` sont des débuts de lecture à l'intérieur d'un bloc ou d'une
/// étendue que 4 095, 4 097 et 65 535 franchissent déjà.
#[test]
fn read_at_offsets_and_end_of_file() {
    let (dev, files) = sample();
    let fs = Filesystem::mount(dev).unwrap();
    let light = ["vide", "un", "ligne3072", "etendue3073", "d/sous/profond"];
    for (path, content) in &files {
        if cfg!(miri) && !light.contains(&path.as_str()) {
            continue;
        }
        let (id, _) = fs.resolve(path.as_bytes(), &mut budget()).unwrap();
        let len = content.len();
        let points: Vec<usize> = if cfg!(miri) {
            // Au-delà de `len + 1`, une position ne lit rien de plus que
            // `len + 1` : sous Miri, chaque position n'est lue qu'une fois.
            let mut points = vec![0, 4095, 4097, 65535, len.saturating_sub(1), len, len + 1];
            points.retain(|&p| p <= len + 1);
            points.sort_unstable();
            points.dedup();
            points
        } else {
            vec![
                0,
                1,
                4095,
                4096,
                4097,
                65535,
                65536,
                len / 2,
                len.saturating_sub(1),
                len,
                len + 1,
            ]
        };
        for &off in &points {
            let mut buf = vec![0xEEu8; 9000];
            let n = fs.read_at(id, off as u64, &mut buf, &mut budget()).unwrap();
            let want = if off >= len { 0 } else { (len - off).min(9000) };
            assert_eq!(n, want, "{path} à {off}");
            if n > 0 {
                assert_eq!(&buf[..n], &content[off..off + n], "{path} à {off}");
            }
        }
    }
}

#[test]
fn large_directory_lookup_and_pagination() {
    let n = if cfg!(miri) { 40 } else { 2000 };
    let names: Vec<String> = (0..n)
        .map(|i| format!("{i:05}-{}", "x".repeat(i % 200)))
        .collect();
    let spec: Vec<(String, Vec<u8>)> = names
        .iter()
        .map(|s| (format!("grand/{s}"), s.as_bytes().to_vec()))
        .collect();
    let spec_ref: Vec<(&str, &[u8])> = spec
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_slice()))
        .collect();
    let dev = image(&spec_ref, if cfg!(miri) { 256 } else { 8192 });
    let fs = Filesystem::mount(dev).unwrap();
    let (dir, _) = fs.resolve(b"grand", &mut budget()).unwrap();
    assert_eq!(fs.stat(dir, &mut budget()).unwrap().size, n as u64);
    let mut seen = Vec::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let page = fs.list(dir, after.as_deref(), 64, &mut budget()).unwrap();
        if page.is_empty() {
            break;
        }
        assert!(page.len() <= 64);
        after = Some(page.last().unwrap().name.clone());
        seen.extend(page.into_iter().map(|e| e.name));
    }
    let mut sorted: Vec<Vec<u8>> = names.iter().map(|s| s.as_bytes().to_vec()).collect();
    sorted.sort();
    assert_eq!(seen, sorted);
    for s in names.iter().step_by(if cfg!(miri) { 7 } else { 1 }) {
        let (id, kind) = fs.lookup(dir, s.as_bytes(), &mut budget()).unwrap();
        assert_eq!(kind, ObjectKind::File);
        assert_eq!(read_all(&fs, id), s.as_bytes());
    }
    assert_eq!(
        fs.lookup(dir, b"absent", &mut budget()),
        Err(Error::NotFound)
    );
    assert_eq!(fs.lookup(dir, b"", &mut budget()), Err(Error::InvalidName));
    // Avant le premier nom et après le dernier.
    assert_eq!(fs.lookup(dir, b"!", &mut budget()), Err(Error::NotFound));
    assert_eq!(fs.lookup(dir, b"~", &mut budget()), Err(Error::NotFound));
}

#[test]
fn paths() {
    let dev = image(&[("a/b/c", b"x"), ("f", b"y")], 128);
    let fs = Filesystem::mount(dev).unwrap();
    let c = fs.resolve(b"a/b/c", &mut budget()).unwrap();
    assert_eq!(fs.resolve(b"/a//b/c/", &mut budget()).unwrap(), c);
    assert_eq!(
        fs.resolve(b"", &mut budget()).unwrap(),
        (OBJ_ROOT, ObjectKind::Directory)
    );
    assert_eq!(
        fs.resolve(b"/", &mut budget()).unwrap(),
        (OBJ_ROOT, ObjectKind::Directory)
    );
    for bad in [&b"a/../a/b/c"[..], b"a/./b", b"..", b"a/b\0/c"] {
        assert_eq!(
            fs.resolve(bad, &mut budget()),
            Err(Error::InvalidName),
            "{bad:?}"
        );
    }
    assert_eq!(fs.resolve(b"f/x", &mut budget()), Err(Error::NotADirectory));
    assert_eq!(fs.resolve(b"a/x", &mut budget()), Err(Error::NotFound));
    let long = vec![b'a'; MAX_PATH_LEN + 1];
    assert_eq!(fs.resolve(&long, &mut budget()), Err(Error::InvalidName));
    // Lire un dossier, lister un fichier.
    let (a, _) = fs.resolve(b"a", &mut budget()).unwrap();
    let (f, _) = fs.resolve(b"f", &mut budget()).unwrap();
    assert_eq!(
        fs.read_at(a, 0, &mut [0; 4], &mut budget()),
        Err(Error::NotAFile)
    );
    assert_eq!(
        fs.list(f, None, 4, &mut budget()),
        Err(Error::NotADirectory)
    );
    // Objets inexistants ou réservés.
    for id in [0, 1, 3, 4, 15, 1 << 40, u64::MAX] {
        assert!(fs.stat(id, &mut budget()).is_err(), "objet {id}");
    }
    let next = fs.superblock().next_object;
    assert_eq!(fs.stat(next, &mut budget()), Err(Error::NotFound));
}

#[test]
fn mount_picks_the_highest_valid_copy() {
    let dev = image(&[("f", b"z")], 128);
    let fs = Filesystem::mount(dev.clone()).unwrap();
    let sb = *fs.superblock();
    assert_eq!(sb.generation, 1);
    let r = fs.report();
    assert_eq!(r.copies[0], CopyState::Empty);
    assert_eq!(r.copies[1], CopyState::Valid(1));
    assert_eq!(r.copies[2], CopyState::Empty);
    assert_eq!(r.copies[3], CopyState::Valid(1));
    assert!(!r.disagreement);

    // Primaire de la case 1 abîmé : le miroir suffit.
    let mut d = dev.clone();
    d.block_mut(1).unwrap()[50] ^= 1;
    let fs = Filesystem::mount(d.clone()).unwrap();
    assert_eq!(fs.superblock().generation, 1);
    assert_eq!(
        fs.report().copies[1],
        CopyState::Invalid(FormatError::BadSuperblockChecksum)
    );
    // Les deux copies abîmées : plus rien.
    d.block_mut(127).unwrap()[50] ^= 1;
    assert_eq!(Filesystem::mount(d).err(), Some(Error::NoValidSuperblock));

    // Une génération plus haute dans le seul miroir de la case 0 l'emporte.
    let mut d = dev.clone();
    let mut s2 = sb;
    s2.generation = 2;
    s2.mirror = true;
    *d.block_mut(126).unwrap() = s2.encode().unwrap();
    let fs = Filesystem::mount(d.clone()).unwrap();
    assert_eq!(fs.superblock().generation, 2);
    assert!(fs.superblock().mirror);
    // Un superbloc valide mais à la mauvaise place est refusé.
    let mut d = dev.clone();
    *d.block_mut(0).unwrap() = *d.block_mut(1).unwrap();
    let fs = Filesystem::mount(d).unwrap();
    assert_eq!(
        fs.report().copies[0],
        CopyState::Invalid(FormatError::BadSlot)
    );
    // Primaire et miroir de même génération mais différents : signalé.
    let mut d = dev;
    let mut s3 = Superblock::decode(d.block_mut(127).unwrap(), 127, 128).unwrap();
    s3.commit_time += 1;
    *d.block_mut(127).unwrap() = s3.encode().unwrap();
    let fs = Filesystem::mount(d).unwrap();
    assert!(fs.report().disagreement);
}

/// Relecture n° 1, m5 : `check` compare les copies ; une copie refusée,
/// illisible, divergente ou en retard sur son jumeau dégrade le volume.
#[test]
fn mount_report_tells_degraded_copies() {
    use CopyState::{Empty, Invalid, Io, Valid};
    let report = |copies, disagreement| MountReport {
        copies,
        disagreement,
    };
    let bad = Invalid(FormatError::BadMagic);
    for (copies, disagreement, want) in [
        ([Empty, Valid(1), Empty, Valid(1)], false, false),
        ([Valid(2), Valid(1), Valid(2), Valid(1)], false, false),
        ([Valid(2), Valid(1), Valid(2), Valid(1)], true, true),
        ([Empty, bad, Empty, Valid(1)], false, true),
        ([Empty, Valid(1), Empty, bad], false, true),
        ([Io, Valid(1), Empty, Valid(1)], false, true),
        ([Empty, Valid(1), Io, Valid(1)], false, true),
        // Primaire et miroir illisibles tous deux : égaux entre eux, mais
        // dégradés.
        ([Io, Valid(1), Io, Valid(1)], false, true),
        ([bad, Valid(1), bad, Valid(1)], false, true),
        ([Valid(2), Valid(1), Empty, Valid(1)], false, true),
        ([Empty, Valid(1), Valid(2), Valid(1)], false, true),
        ([Valid(2), Valid(1), Valid(4), Valid(1)], false, true),
        ([Empty, Valid(3), Empty, Valid(1)], false, true),
    ] {
        assert_eq!(
            report(copies, disagreement).degraded(),
            want,
            "{copies:?} {disagreement}"
        );
    }
}

#[test]
fn a_grown_partition_still_mounts() {
    // Relecture n° 1, I7 : agrandir la partition laisse le volume à sa taille
    // (miroirs aux deux derniers blocs du volume), lisible et sain.
    let dev = image(&[("f", b"z")], 128);
    for extra in [1u64, 7, 1000] {
        let mut bigger = MemDevice::new(128 + extra);
        for i in 0..128 {
            let mut b = [0u8; 4096];
            dev.read_block(i, &mut b).unwrap();
            *bigger.block_mut(i).unwrap() = b;
        }
        let fs = Filesystem::mount(bigger).unwrap();
        assert_eq!(fs.superblock().total_blocks, 128);
        assert!(!fs.report().degraded(), "{:?}", fs.report());
        let (id, _) = fs.resolve(b"f", &mut budget()).unwrap();
        assert_eq!(read_all(&fs, id), b"z");
        let r = check(&fs, &CheckLimits::default());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }
    // Plus petite que le volume : rien ne se monte.
    let mut smaller = MemDevice::new(127);
    for i in 0..127 {
        let mut b = [0u8; 4096];
        dev.read_block(i, &mut b).unwrap();
        *smaller.block_mut(i).unwrap() = b;
    }
    assert_eq!(
        Filesystem::mount(smaller).err(),
        Some(Error::NoValidSuperblock)
    );
    assert_eq!(
        Filesystem::mount(MemDevice::new(10)).err(),
        Some(Error::NoValidSuperblock)
    );
}

#[test]
fn a_newer_format_or_unknown_incompatible_feature_refuses_the_volume() {
    // Une copie d'une autre version, ou à fonction incompatible inconnue,
    // même dans la case la plus ancienne : le volume entier est refusé, sans
    // repli sur une autre génération (relecture n° 1, I4).
    use ardoise_format::crc32c::crc32c;
    let dev = image(&[("f", b"z")], 128);
    for (pos, off, val) in [
        (1u64, 8usize, 3u8),
        (127, 8, 3),
        // Le bit 0, le chiffrement, est connu depuis 0.19.0, le bit 1, les
        // dates, depuis 0.20.0 : le bit 2 ne l'est pas.
        (1, 20, 2 | 4),
        (127, 23, 0x80),
    ] {
        let mut d = dev.clone();
        let b = d.block_mut(pos).unwrap();
        b[off] = val;
        let s = u64::from(crc32c(&b[..4088]));
        b[4088..].copy_from_slice(&s.to_le_bytes());
        assert_eq!(
            Filesystem::mount(d).err(),
            Some(Error::Unsupported),
            "bloc {pos}, octet {off}"
        );
    }
    // Lecture seule compatible inconnue (le bit 0, les objets comptés par
    // domaine, est connu depuis 0.18.0) : le volume se monte, et le dit.
    let mut d = dev.clone();
    for pos in [1u64, 127] {
        let b = d.block_mut(pos).unwrap();
        b[24] = 2;
        let s = u64::from(crc32c(&b[..4088]));
        b[4088..].copy_from_slice(&s.to_le_bytes());
    }
    let fs = Filesystem::mount(d).unwrap();
    assert!(fs.superblock().read_only_features());
}

#[test]
fn budget_is_enforced_and_counted() {
    let (dev, files) = sample();
    let fs = Filesystem::mount(Counting::new(dev)).unwrap();
    for (path, content) in &files {
        let mut b = budget();
        let before = fs.device().reads();
        let (id, _) = fs.resolve(path.as_bytes(), &mut b).unwrap();
        let mut buf = vec![0u8; content.len()];
        fs.read_at(id, 0, &mut buf, &mut b).unwrap();
        // Chaque lecture de bloc a été débitée.
        assert_eq!(fs.device().reads() - before, b.used(), "{path}");
    }
    // Un budget trop petit rend WorkLimit, sans lire au-delà.
    let (id, _) = fs.resolve(b"gros", &mut budget()).unwrap();
    for limit in [0u64, 1, 2, 5, 17] {
        let mut b = Budget::new(limit);
        let before = fs.device().reads();
        let mut buf = vec![0u8; 200_000];
        assert_eq!(
            fs.read_at(id, 0, &mut buf, &mut b),
            Err(Error::WorkLimit),
            "{limit}"
        );
        assert!(fs.device().reads() - before <= limit);
    }
}

#[test]
fn corruption_is_local_to_its_object() {
    let dev = image(
        &[
            ("a", &bytes(1, 10_000)),
            ("b", &bytes(2, 10_000)),
            ("c", b"court"),
        ],
        128,
    );
    let fs = Filesystem::mount(dev.clone()).unwrap();
    let (a, _) = fs.resolve(b"a", &mut budget()).unwrap();
    let data_block = fs.extents(a, &mut budget()).unwrap()[0].physical;
    let node_c = fs
        .node_pointer(fs.resolve(b"c", &mut budget()).unwrap().0, &mut budget())
        .unwrap()
        .block;
    let mut d = dev;
    d.block_mut(data_block).unwrap()[100] ^= 0x40;
    d.block_mut(node_c).unwrap()[3000] ^= 0x01;
    let fs = Filesystem::mount(d).unwrap();
    let mut buf = vec![0u8; 10_000];
    assert_eq!(
        fs.read_at(a, 0, &mut buf, &mut budget()),
        Err(Error::Corrupted {
            block: data_block,
            object: a,
            reason: FormatError::BadChecksum
        })
    );
    // Tout `a` tient dans une seule étendue (3 blocs) : toute lecture de `a`
    // échoue, les autres objets restent lisibles.
    assert!(fs.read_at(a, 8192, &mut buf, &mut budget()).is_err());
    let (b, _) = fs.resolve(b"b", &mut budget()).unwrap();
    assert_eq!(read_all(&fs, b), bytes(2, 10_000));
    assert!(matches!(
        fs.resolve(b"c", &mut budget())
            .and_then(|(c, _)| fs.stat(c, &mut budget())),
        Err(Error::Corrupted {
            reason: FormatError::BadChecksum,
            ..
        })
    ));
}

#[test]
fn concurrent_readers_agree() {
    let (dev, files) = sample();
    let fs = Filesystem::mount(dev).unwrap();
    let threads = if cfg!(miri) { 2 } else { 8 };
    std::thread::scope(|s| {
        for t in 0..threads {
            let fs = &fs;
            let files = &files;
            s.spawn(move || {
                for (i, (path, content)) in files.iter().enumerate() {
                    if (i + t) % 2 == 0 || !cfg!(miri) {
                        let (id, _) = fs.resolve(path.as_bytes(), &mut budget()).unwrap();
                        assert_eq!(&read_all(fs, id), content);
                    }
                }
            });
        }
    });
}

#[test]
fn build_refuses_what_the_format_cannot_hold() {
    let mut dev = MemDevice::new(64);
    let big = bytes(5, 70 * 4096);
    assert_eq!(
        build(&mut dev, &tree(&[("f", &big)]), &options(64)).err(),
        Some(BuildError::NoSpace)
    );
    let mut root = Dir::new();
    root.entries.insert(b"..".to_vec(), Entry::File(vec![]));
    assert_eq!(
        build(&mut dev, &root, &options(64)).err(),
        Some(BuildError::BadName)
    );
    let mut dev = MemDevice::new(63);
    assert_eq!(
        build(&mut dev, &Dir::new(), &options(63)).err(),
        Some(BuildError::BadVolumeSize)
    );
    let mut dev = MemDevice::new(64);
    assert_eq!(
        build(&mut dev, &Dir::new(), &options(65)).err(),
        Some(BuildError::BadVolumeSize)
    );
    // Le plus petit volume se construit et se monte.
    let mut dev = MemDevice::new(64);
    build(&mut dev, &Dir::new(), &options(64)).unwrap();
    let fs = Filesystem::mount(dev).unwrap();
    assert!(
        fs.list(OBJ_ROOT, None, 1, &mut budget())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn check_accepts_a_fresh_image_and_finds_damage() {
    let (dev, _) = sample();
    let fs = Filesystem::mount(dev.clone()).unwrap();
    let r = check(&fs, &CheckLimits::default());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.files, 7);
    assert_eq!(r.directories, 4);
    assert_eq!(r.used_blocks, fs.superblock().used_blocks);
    let (id, _) = fs.resolve(b"etendue3073", &mut budget()).unwrap();
    let blk = fs.extents(id, &mut budget()).unwrap()[0].physical;
    let mut d = dev;
    d.block_mut(blk).unwrap()[5] ^= 1;
    let fs = Filesystem::mount(d).unwrap();
    let r = check(&fs, &CheckLimits::default());
    assert_eq!(
        r.errors,
        vec![Error::Corrupted {
            block: blk,
            object: id,
            reason: FormatError::BadChecksum
        }]
    );
}

#[test]
fn bytes_are_read_across_blocks_and_never_past_the_end() {
    let mut dev = MemDevice::new(3);
    for (i, byte) in dev.block_mut(0).unwrap().iter_mut().enumerate() {
        *byte = i as u8;
    }
    dev.block_mut(1).unwrap().fill(0xAA);
    dev.block_mut(2).unwrap().fill(0xBB);
    let mut buf = [0u8; 8];
    read_bytes(&dev, 4092, &mut buf).unwrap();
    assert_eq!(buf, [252, 253, 254, 255, 0xAA, 0xAA, 0xAA, 0xAA]);
    let mut long = vec![0u8; 4096 + 10];
    read_bytes(&dev, 4090, &mut long).unwrap();
    assert_eq!(long[5], 255);
    assert_eq!(long[6], 0xAA);
    assert_eq!(long[4096 + 9], 0xBB);
    read_bytes(&dev, 3 * 4096 - 8, &mut buf).unwrap();
    assert_eq!(buf, [0xBB; 8]);
    assert_eq!(read_bytes(&dev, 3 * 4096 - 7, &mut buf), Err(IoError));
    assert_eq!(read_bytes(&dev, u64::MAX - 3, &mut buf), Err(IoError));
    assert_eq!(read_bytes(&dev, 3 * 4096, &mut []), Ok(()));
}
