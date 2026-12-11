//! Non-régression de la relecture adversariale n° 1 (preuves P1 à P12 et
//! mutants manuels M1 à M16) : chaque test forge une image où **une seule**
//! règle est violée (sommes recalculées jusqu'au superbloc, comme
//! l'attaquant M1) et exige le bon comportement, à l'erreur exacte.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use ardoise_core::{
    BlockDeviceMut, Budget, BuildOptions, CheckLimits, CheckReport, Dir, Entry, Error, Filesystem,
    MemDevice, build, check,
};
use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    Block, BlockKind, DirEntry, DirNode, Domain, DomainKind, Extent, ExtentNode, FormatError,
    NodeContent, ObjectKind, ObjectNode, Pointer, Superblock, bitmap_get, bitmap_set, radix_entry,
};

fn opts(n: u64) -> BuildOptions {
    BuildOptions {
        total_blocks: n,
        uuid: [0; 16],
        time: 0,
        reserved_blocks: None,
    }
}

/// Image saine : un fichier `a` (objet 16, en ligne).
fn base(n: u64) -> MemDevice {
    let mut root = Dir::new();
    root.entries
        .insert(b"a".to_vec(), Entry::File(b"bonjour".to_vec()));
    let mut dev = MemDevice::new(n);
    build(&mut dev, &root, &opts(n)).unwrap();
    dev
}

fn sb(dev: &MemDevice) -> Superblock {
    *Filesystem::mount(dev).unwrap().superblock()
}

fn put(dev: &mut MemDevice, at: u64, b: &Block) {
    dev.write_block(at, b).unwrap();
}

fn write_sb(dev: &mut MemDevice, s: &Superblock) {
    for mirror in [false, true] {
        let c = Superblock { mirror, ..*s };
        put(dev, c.location(), &c.encode().unwrap());
    }
}

fn ptr_to(dev: &MemDevice, block: u64, kind: BlockKind, level: u8) -> Pointer {
    Pointer {
        block,
        birth: 1,
        checksum: crc32c(dev.block(block).unwrap()),
        kind,
        level,
    }
}

/// `build` alloue les blocs 2.. d'un seul tenant.
fn first_free(s: &Superblock) -> u64 {
    s.used_blocks - 2
}

fn get_node(dev: &MemDevice, id: u64) -> ObjectNode {
    let s = sb(dev);
    assert_eq!(s.object_table.level, 0);
    let p = radix_entry(dev.block(s.object_table.block).unwrap(), id)
        .unwrap()
        .unwrap();
    ObjectNode::decode(dev.block(p.block).unwrap()).unwrap()
}

/// Réécrit le nœud d'un objet en place, sommes recalculées jusqu'au
/// superbloc (table des objets d'un seul niveau).
fn set_node(dev: &mut MemDevice, node: &ObjectNode) {
    let mut s = sb(dev);
    let rb = s.object_table.block;
    let mut radix = *dev.block(rb).unwrap();
    let mut p = radix_entry(&radix, node.id).unwrap().unwrap();
    let nb = node.encode().unwrap();
    put(dev, p.block, &nb);
    p.checksum = crc32c(&nb);
    let i = node.id as usize;
    radix[i * 32..i * 32 + 32].copy_from_slice(&Pointer::encode(Some(&p)));
    put(dev, rb, &radix);
    s.object_table.checksum = crc32c(&radix);
    write_sb(dev, &s);
}

/// Marque des blocs alloués dans la feuille 0 de la carte (un niveau).
fn mark_used(dev: &mut MemDevice, blocks: impl Iterator<Item = u64>) {
    set_bits(dev, blocks, true);
}

/// Met les bits de blocs de la feuille 0 à `value`, compte du superbloc
/// ajusté, sommes recalculées.
fn set_bits(dev: &mut MemDevice, blocks: impl Iterator<Item = u64>, value: bool) {
    let mut s = sb(dev);
    let rb = s.space_map.block;
    let mut radix = *dev.block(rb).unwrap();
    let mut p = radix_entry(&radix, 0).unwrap().unwrap();
    let mut bm = *dev.block(p.block).unwrap();
    for b in blocks {
        if bitmap_get(&bm, b) != value {
            bitmap_set(&mut bm, b, value);
            if value {
                s.used_blocks += 1;
            } else {
                s.used_blocks -= 1;
            }
        }
    }
    put(dev, p.block, &bm);
    p.checksum = crc32c(&bm);
    radix[0..32].copy_from_slice(&Pointer::encode(Some(&p)));
    put(dev, rb, &radix);
    s.space_map.checksum = crc32c(&radix);
    write_sb(dev, &s);
}

fn run_check(dev: &MemDevice) -> CheckReport {
    check(&Filesystem::mount(dev).unwrap(), &CheckLimits::default())
}

fn corrupted(object: u64, reason: FormatError) -> impl Fn(&Error) -> bool {
    move |e| matches!(e, Error::Corrupted { object: o, reason: r, .. } if *o == object && *r == reason)
}

fn domains_of(dev: &MemDevice) -> Vec<Domain> {
    let NodeContent::Inline(raw) = get_node(dev, 1).content else {
        panic!("table des domaines hors ligne")
    };
    raw.chunks_exact(32)
        .map(|c| Domain::decode(c.try_into().unwrap()).unwrap())
        .collect()
}

/// P4 (m3) : le domaine 0 est le système, sans limite, d'identité 0.
#[test]
fn p4_domain_zero_must_be_the_system() {
    let dev = base(64);
    let d = domains_of(&dev)[0];
    for bad in [
        Domain {
            kind: DomainKind::Cache,
            ..d
        },
        Domain {
            limit: d.usage,
            ..d
        },
        Domain {
            identity: 0xDEAD_BEEF,
            ..d
        },
    ] {
        let mut dev = base(64);
        let mut n = get_node(&dev, 1);
        n.content = NodeContent::Inline(bad.encode().to_vec());
        set_node(&mut dev, &n);
        let r = run_check(&dev);
        assert_eq!(r.errors.len(), 1, "{bad:?} : {:?}", r.errors);
        assert!(corrupted(1, FormatError::BadSystemDomain)(&r.errors[0]));
    }
    // Un second domaine de genre système est refusé aussi.
    let mut dev = base(64);
    let mut n = get_node(&dev, 1);
    let mut raw = d.encode().to_vec();
    raw.extend_from_slice(
        &Domain {
            limit: 5,
            usage: 0,
            ..d
        }
        .encode(),
    );
    n.size = 64;
    n.content = NodeContent::Inline(raw);
    set_node(&mut dev, &n);
    let r = run_check(&dev);
    assert!(
        r.errors
            .iter()
            .any(corrupted(1, FormatError::BadSystemDomain)),
        "{:?}",
        r.errors
    );
}

/// Table de `count` domaines (liste d'étendues), usages justes.
fn with_domains(count: u64) -> MemDevice {
    let mut dev = base(1024);
    let free = first_free(&sb(&dev));
    let old = domains_of(&dev)[0];
    let size = count * 32;
    let nblocks = size.div_ceil(4096);
    let mut raw = Domain {
        usage: old.usage + nblocks,
        ..old
    }
    .encode()
    .to_vec();
    for i in 1..count {
        raw.extend_from_slice(
            &Domain {
                limit: 0,
                usage: 0,
                identity: i,
                kind: DomainKind::User,
                key: 0,
            }
            .encode(),
        );
    }
    raw.resize((nblocks * 4096) as usize, 0);
    let mut extents = Vec::new();
    for (k, chunk) in raw.chunks(16 * 4096).enumerate() {
        let at = free + 16 * k as u64;
        for (j, b) in chunk.chunks(4096).enumerate() {
            put(&mut dev, at + j as u64, b.try_into().unwrap());
        }
        extents.push(Extent {
            logical: (16 * k) as u32,
            length: (chunk.len() / 4096) as u16,
            physical: at,
            birth: 1,
            checksum: crc32c(chunk),
        });
    }
    let mut node = get_node(&dev, 1);
    node.size = size;
    node.blocks = 1 + nblocks;
    node.content = NodeContent::Extents(extents);
    set_node(&mut dev, &node);
    mark_used(&mut dev, free..free + nblocks);
    dev
}

/// P5 (I3, M1) : la conception borne la table à 32 768 domaines ; `check`
/// accepte la borne et refuse au-delà, à l'erreur exacte.
#[test]
#[cfg_attr(miri, ignore)]
fn p5_at_most_32768_domains() {
    let ok = run_check(&with_domains(32768));
    assert!(ok.errors.is_empty(), "{:?}", ok.errors);
    let ko = run_check(&with_domains(32769));
    assert_eq!(ko.errors.len(), 1, "{:?}", ko.errors);
    assert!(corrupted(1, FormatError::BadSize)(&ko.errors[0]));
}

/// P6 (m2) : un fichier fait au plus 2³² blocs (2⁴⁴ octets), bornes comprises.
#[test]
fn p6_file_size_bound_is_inclusive() {
    let mut dev = base(64);
    let mut node = get_node(&dev, 16);
    node.size = 1u64 << 44;
    node.content = NodeContent::Extents(Vec::new());
    node.blocks = 1;
    set_node(&mut dev, &node);
    assert!(run_check(&dev).errors.is_empty());
    let fs = Filesystem::mount(&dev).unwrap();
    assert_eq!(fs.stat(16, &mut Budget::new(100)).unwrap().size, 1 << 44);
    let big = ObjectNode {
        size: (1 << 44) + 1,
        ..node
    };
    assert_eq!(big.validate(), Err(FormatError::BadSize));
}

/// P7 (m4) : `resolve` rend le genre du nœud ; une entrée qui ment sur le
/// genre est une corruption.
#[test]
fn p7_resolve_checks_the_node_kind() {
    let mut dev = base(64);
    let mut root = get_node(&dev, 2);
    let NodeContent::Directory(Some(mut leaf)) = root.content.clone() else {
        panic!()
    };
    let mut b = *dev.block(leaf.block).unwrap();
    assert_eq!(b[40], 1);
    b[40] = 2;
    put(&mut dev, leaf.block, &b);
    leaf.checksum = crc32c(&b);
    root.content = NodeContent::Directory(Some(leaf));
    set_node(&mut dev, &root);
    let fs = Filesystem::mount(&dev).unwrap();
    let got = fs.resolve(b"a", &mut Budget::new(100));
    assert!(
        matches!(got, Err(ref e) if corrupted(16, FormatError::BadObjectKind)(e)),
        "{got:?}"
    );
}

/// P12 (M4) : un trou se lit en zéros même dans un tampon prérempli.
#[test]
fn p12_hole_reads_as_zeros_in_a_dirty_buffer() {
    let mut dev = base(64);
    let mut node = get_node(&dev, 16);
    node.size = 8192;
    node.content = NodeContent::Extents(Vec::new());
    set_node(&mut dev, &node);
    let fs = Filesystem::mount(&dev).unwrap();
    let mut buf = vec![0xAAu8; 8192];
    let n = fs.read_at(16, 0, &mut buf, &mut Budget::new(100)).unwrap();
    assert_eq!(n, 8192);
    assert!(buf.iter().all(|&b| b == 0));
}

/// M14 : le compte de blocs d'un objet est vérifié pour lui-même (et non
/// seulement à travers l'usage du domaine).
#[test]
fn m14_object_block_count_is_checked() {
    let mut dev = base(64);
    let mut node = get_node(&dev, 16);
    node.blocks += 1;
    set_node(&mut dev, &node);
    let r = run_check(&dev);
    assert!(
        r.errors
            .iter()
            .any(corrupted(16, FormatError::UsageMismatch)),
        "{:?}",
        r.errors
    );
}

/// M16 : « blocs utilisés » du superbloc égale le compte de la carte.
#[test]
fn m16_used_blocks_must_equal_the_map() {
    let mut dev = base(64);
    let mut s = sb(&dev);
    s.used_blocks += 1;
    write_sb(&mut dev, &s);
    let r = run_check(&dev);
    assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
    assert!(corrupted(0, FormatError::SpaceMapMismatch)(&r.errors[0]));
}

/// M2 : un bloc atteint dont la feuille de carte est absente (« tous
/// libres ») est une incohérence de la carte.
#[test]
#[cfg_attr(miri, ignore)]
fn m2_reached_block_in_an_absent_leaf() {
    let n = 65536;
    let mut dev = base(n);
    let mut s = sb(&dev);
    assert_eq!(s.space_map.level, 0);
    // La feuille 1 ne porte que les deux derniers superblocs : on la
    // retire, on décompte ses deux bits et on libère son bloc dans la
    // feuille 0. Seule règle violée : les superblocs N − 2 et N − 1,
    // atteints, sont dans une feuille absente.
    let rb = s.space_map.block;
    let mut radix = *dev.block(rb).unwrap();
    let leaf1 = radix_entry(&radix, 1).unwrap().unwrap();
    radix[32..64].fill(0);
    put(&mut dev, rb, &radix);
    s.space_map.checksum = crc32c(&radix);
    s.used_blocks -= 2;
    write_sb(&mut dev, &s);
    set_bits(&mut dev, std::iter::once(leaf1.block), false);
    let r = run_check(&dev);
    assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
    assert!(
        matches!(
            r.errors[0],
            Error::Corrupted {
                block: 0,
                object: 0,
                reason: FormatError::SpaceMapMismatch
            }
        ),
        "{:?}",
        r.errors
    );
}

/// M3 : une feuille d'arbre d'étendues ne dépasse pas `ceil(taille / 4096)`
/// à la lecture non plus.
#[test]
fn m3_tree_extent_beyond_size_is_refused_by_reads() {
    let mut dev = base(256);
    let free = first_free(&sb(&dev));
    put(&mut dev, free, &[0u8; 4096]);
    put(&mut dev, free + 1, &[0u8; 4096]);
    let crc = crc32c(&[0u8; 8192]);
    let extents = vec![Extent {
        logical: 0,
        length: 2,
        physical: free,
        birth: 1,
        checksum: crc,
    }];
    put(
        &mut dev,
        free + 2,
        &ExtentNode::Leaf(extents).encode(16, 1, 0).unwrap(),
    );
    let root = ptr_to(&dev, free + 2, BlockKind::ExtentTree, 0);
    let mut node = get_node(&dev, 16);
    node.size = 4096; // un bloc, l'étendue en couvre deux
    node.content = NodeContent::ExtentTree(root);
    node.blocks = 4;
    set_node(&mut dev, &node);
    mark_used(&mut dev, free..free + 3);
    let fs = Filesystem::mount(&dev).unwrap();
    let mut buf = vec![0u8; 4096];
    for r in [
        fs.read_at(16, 0, &mut buf, &mut Budget::new(100))
            .map(|_| ()),
        fs.extents(16, &mut Budget::new(100)).map(|_| ()),
    ] {
        assert!(
            matches!(r, Err(ref e) if corrupted(16, FormatError::ExtentBeyondSize)(e)),
            "{r:?}"
        );
    }
}

/// M5 : un nom égal à la borne haute de son sous-arbre (il serait dans deux
/// sous-arbres) est refusé.
#[test]
fn m5_key_equal_to_the_upper_bound_is_refused() {
    let mut dev = base(256);
    let free = first_free(&sb(&dev));
    let entry = |name: &[u8]| DirEntry {
        name: name.to_vec(),
        object: 16,
        kind: ObjectKind::File,
    };
    put(
        &mut dev,
        free,
        &DirNode::Leaf(vec![entry(b"a"), entry(b"b")])
            .encode(2, 1, 0)
            .unwrap(),
    );
    put(
        &mut dev,
        free + 1,
        &DirNode::Leaf(vec![entry(b"c")]).encode(2, 1, 0).unwrap(),
    );
    let l0 = ptr_to(&dev, free, BlockKind::DirTree, 0);
    let l1 = ptr_to(&dev, free + 1, BlockKind::DirTree, 0);
    put(
        &mut dev,
        free + 2,
        &DirNode::Inner(vec![(b"a".to_vec(), l0), (b"b".to_vec(), l1)])
            .encode(2, 1, 1)
            .unwrap(),
    );
    let mut root = get_node(&dev, 2);
    root.content = NodeContent::Directory(Some(ptr_to(&dev, free + 2, BlockKind::DirTree, 1)));
    set_node(&mut dev, &root);
    let fs = Filesystem::mount(&dev).unwrap();
    let r = fs.list(2, None, 10, &mut Budget::new(100));
    assert!(
        matches!(r, Err(ref e) if corrupted(2, FormatError::KeyOutOfBounds)(e)),
        "{r:?}"
    );
}
