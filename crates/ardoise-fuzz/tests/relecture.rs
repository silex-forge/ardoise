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
    BlockDevice, BlockDeviceMut, Budget, BuildOptions, CheckLimits, CheckReport, Dir, Entry, Error,
    Filesystem, FsWriter, MemDevice, WriteOptions, build, check, memory_bound,
};
use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    Block, BlockKind, DOMAIN_SIZE, DirEntry, DirNode, Domain, DomainKind, Extent, ExtentNode,
    FormatError, MAX_DOMAINS, NodeContent, OBJ_ROOT, ObjectKind, ObjectNode, Pointer, Superblock,
    bitmap_get, bitmap_set, encode_radix, radix_entry, seal_bitmap,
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
    let i = 32 + 32 * node.id as usize;
    radix[i..i + 32].copy_from_slice(&Pointer::encode(Some(&p)));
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
    seal_bitmap(&mut bm, 0, 1).unwrap();
    put(dev, p.block, &bm);
    p.checksum = crc32c(&bm);
    radix[32..64].copy_from_slice(&Pointer::encode(Some(&p)));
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
    raw.chunks_exact(DOMAIN_SIZE)
        .map(|c| Domain::decode(c.try_into().unwrap()).unwrap())
        .collect()
}

/// P4 (m3) : le domaine 0 est le système, sans limite, d'utilisateur et
/// d'application 0.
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
            user: 0xDEAD_BEEF,
            ..d
        },
        Domain {
            application: 1,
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
    n.size = 2 * DOMAIN_SIZE as u64;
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

/// 0.18.0 : `check` recompte les objets de chaque domaine sur un volume
/// qui dit les compter, et refuse un compte faux dans un sens comme dans
/// l'autre ; sur un volume qui ne le dit pas, le compte n'est pas une
/// promesse.
#[test]
fn objects_of_each_domain_are_recounted() {
    let mut w = FsWriter::mount(base(64), WriteOptions::default()).unwrap();
    let dom = w.create_domain(30, 1, 1, DomainKind::Data).unwrap();
    let budget = &mut Budget::new(1 << 20);
    let d = w
        .create(OBJ_ROOT, b"d", ObjectKind::Directory, budget)
        .unwrap();
    w.set_domain(d, dom, budget).unwrap();
    w.create(d, b"x", ObjectKind::File, budget).unwrap();
    w.create(d, b"y", ObjectKind::Directory, budget).unwrap();
    w.sync().unwrap();
    let dev = w.into_device();
    assert!(run_check(&dev).errors.is_empty());
    let honest = domains_of(&dev)[1];
    assert_eq!(honest.objects, 3);
    for objects in [2, 4] {
        let mut dev = dev.clone();
        let mut n = get_node(&dev, 1);
        let NodeContent::Inline(raw) = &mut n.content else {
            panic!("table hors ligne")
        };
        let forged = Domain {
            objects,
            objects_limit: 10,
            ..honest
        };
        raw[DOMAIN_SIZE..2 * DOMAIN_SIZE].copy_from_slice(&forged.encode());
        set_node(&mut dev, &n);
        let r = run_check(&dev);
        assert_eq!(r.errors.len(), 1, "{objects} : {:?}", r.errors);
        assert!(corrupted(1, FormatError::UsageMismatch)(&r.errors[0]));
        // Sans le bit, le compte n'est pas vérifié (volume d'avant 0.18.0).
        let mut old = sb(&dev);
        old.ro_compat = 0;
        write_sb(&mut dev, &old);
        assert!(run_check(&dev).errors.is_empty());
    }
}

/// Table de `count` domaines (liste d'étendues), usages justes.
fn with_domains(count: u64) -> MemDevice {
    let mut dev = base(4096);
    let free = first_free(&sb(&dev));
    let old = domains_of(&dev)[0];
    let size = count * DOMAIN_SIZE as u64;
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
                cipher: 0,
                key_version: 0,
                limit: 0,
                usage: 0,
                user: i,
                application: 0,
                kind: DomainKind::User,
                objects_limit: 0,
                objects: 0,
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
            seal: None,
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
    // Feuilles de 32 512 blocs : la feuille 2 ne porte que les deux derniers
    // superblocs (65 534, 65 535), la feuille 1 est absente. On retire la
    // feuille 2 (en-tête du radix : une entrée de moins), on décompte ses
    // deux bits et on libère son bloc dans la feuille 0. Seule règle violée :
    // les superblocs N − 2 et N − 1, atteints, sont dans une feuille absente.
    let rb = s.space_map.block;
    let mut radix = *dev.block(rb).unwrap();
    assert!(radix_entry(&radix, 1).unwrap().is_none());
    let leaf2 = radix_entry(&radix, 2).unwrap().unwrap();
    radix[32 + 64..32 + 96].fill(0);
    let count = u32::from_le_bytes(radix[4..8].try_into().unwrap());
    radix[4..8].copy_from_slice(&(count - 1).to_le_bytes());
    put(&mut dev, rb, &radix);
    s.space_map.checksum = crc32c(&radix);
    s.used_blocks -= 2;
    write_sb(&mut dev, &s);
    set_bits(&mut dev, std::iter::once(leaf2.block), false);
    let r = run_check(&dev);
    assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
    assert!(
        matches!(
            r.errors[0],
            Error::Corrupted {
                block,
                object: 0,
                reason: FormatError::SpaceMapMismatch
            } if block == n - 2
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
        seal: None,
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

/// Bornes de C1, I1, I2 (relecture n° 1) : quelle que soit l'image, `check` lit au plus
/// 2 N + 4 096 blocs et débite au plus `memory_bound(N, N, N, N, …)`
/// octets — rien de ce qu'elle annonce ne pilote le travail ni la mémoire.
fn assert_bounded(dev: &MemDevice, r: &CheckReport) {
    let n = dev.block_count();
    assert!(r.blocks_read <= 2 * n + 4096, "{} blocs lus", r.blocks_read);
    let bound = memory_bound(n, n, n, n, MAX_DOMAINS);
    assert!(r.memory <= bound, "{} octets > {bound}", r.memory);
    assert!(!r.errors.is_empty(), "image forgée acceptée");
}

fn has(r: &CheckReport, reason: FormatError) -> bool {
    r.errors
        .iter()
        .any(|e| matches!(e, Error::Corrupted { reason: x, .. } if *x == reason))
}

/// Radix dont les entrées désignent un même enfant, sur `levels` niveaux
/// au-dessus de `leaf` ; rend le pointeur de la racine. Le niveau 0 a
/// `first` entrées, les autres 127. Chaque bloc est bien formé pour la
/// position 0 (l'en-tête ne peut dire qu'une position : à toutes les
/// autres, il ment).
fn radix_dag(
    dev: &mut MemDevice,
    mut child: Pointer,
    kind: BlockKind,
    (levels, first): (u8, usize),
    at: u64,
) -> Pointer {
    for l in 0..=levels {
        let n = if l == 0 { first } else { 127 };
        let b = encode_radix(&vec![Some(child); n], kind, l, 0, 1).unwrap();
        put(dev, at + u64::from(l), &b);
        child = ptr_to(dev, at + u64::from(l), kind, l);
    }
    child
}

/// C1 (P1) : carte d'espace en DAG — 127³ feuilles annoncées par 4 blocs.
/// v1 : plus de 4 Gio de mémoire pour une image de 256 Kio. v2 : le
/// premier bloc atteint deux fois est un partage, refusé sans le relire.
#[test]
fn c1_space_map_dag_is_bounded() {
    for levels in [0u8, 1, 2] {
        let mut dev = base(64);
        let mut s = sb(&dev);
        let free = first_free(&s);
        let mut bm = [0u8; 4096];
        bitmap_set(&mut bm, 0, true);
        seal_bitmap(&mut bm, 0, 1).unwrap();
        put(&mut dev, free, &bm);
        let leaf = ptr_to(&dev, free, BlockKind::Bitmap, 0);
        // Niveau 0 sain (une feuille) : seul le partage au-dessus est fautif.
        let first = if levels == 0 { 127 } else { 1 };
        s.space_map = radix_dag(
            &mut dev,
            leaf,
            BlockKind::SpaceMap,
            (levels, first),
            free + 1,
        );
        write_sb(&mut dev, &s);
        let r = run_check(&dev);
        assert_bounded(&dev, &r);
        // Une faute par bloc fautif, pas une par entrée.
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        let want = if levels == 0 {
            // Feuille 1 et suivantes au-delà d'un volume d'une feuille.
            FormatError::SpaceMapMismatch
        } else {
            FormatError::SharedBlock
        };
        assert!(has(&r, want), "{:?}", r.errors);
    }
}

/// I1 (P2) : table des objets en DAG (127⁴ entrées annoncées, prochain
/// identifiant 127⁴, le plus haut qu'elle permet) : la lecture ordinaire passe par la racine mais refuse
/// toute position où l'en-tête ment ; `check` reste borné.
#[test]
fn i1_object_table_dag_is_bounded() {
    let mut dev = base(64);
    let mut s = sb(&dev);
    let root_node = radix_entry(dev.block(s.object_table.block).unwrap(), 2)
        .unwrap()
        .unwrap();
    let free = first_free(&s);
    s.object_table = radix_dag(&mut dev, root_node, BlockKind::ObjectTable, (3, 127), free);
    s.next_object = 127u64.pow(4);
    write_sb(&mut dev, &s);
    let fs = Filesystem::mount(&dev).unwrap();
    // L'objet 127 tombe à la position 127 d'une feuille qui dit 0.
    assert!(matches!(
        fs.stat(127, &mut Budget::new(100)),
        Err(Error::Corrupted {
            reason: FormatError::HeaderMismatch,
            ..
        })
    ));
    let r = run_check(&dev);
    assert_bounded(&dev, &r);
    assert!(has(&r, FormatError::SharedBlock), "{:?}", r.errors);
}

/// I2 (P3) : 101 feuilles de 127 étendues qui désignent les mêmes 16 blocs.
/// v1 : chaque étendue relue et resommée (plus de mille fois l'image). v2 :
/// le second renvoi à un bloc est un partage, constaté sans lecture.
#[test]
fn i2_shared_extents_are_refused_without_rereading() {
    let n = 1024;
    let mut dev = base(n);
    let free = first_free(&sb(&dev));
    let crc = crc32c(&[0u8; 16 * 4096]);
    let leaves = 101u64;
    let mut inner = Vec::new();
    for j in 0..leaves {
        let list: Vec<Extent> = (0..127u64)
            .map(|i| Extent {
                seal: None,
                logical: ((j * 127 + i) * 16) as u32,
                length: 16,
                physical: free,
                birth: 1,
                checksum: crc,
            })
            .collect();
        let at = free + 16 + j;
        put(
            &mut dev,
            at,
            &ExtentNode::Leaf(list).encode(16, 1, 0).unwrap(),
        );
        inner.push((
            ((j * 127) * 16) as u32,
            ptr_to(&dev, at, BlockKind::ExtentTree, 0),
        ));
    }
    let at = free + 16 + leaves;
    put(
        &mut dev,
        at,
        &ExtentNode::Inner(inner).encode(16, 1, 1).unwrap(),
    );
    let mut node = get_node(&dev, 16);
    node.size = leaves * 127 * 16 * 4096;
    node.content = NodeContent::ExtentTree(ptr_to(&dev, at, BlockKind::ExtentTree, 1));
    set_node(&mut dev, &node);
    let r = run_check(&dev);
    assert_bounded(&dev, &r);
    assert!(has(&r, FormatError::SharedBlock), "{:?}", r.errors);
    // Ni relecture ni resomme : au plus un passage sur l'image.
    assert!(r.blocks_read <= 2 * n, "{} blocs lus", r.blocks_read);
}

/// Nom de 4 octets, triés selon `k` (alphabet 0x01..0x7F sans '/').
fn name4(k: u64) -> Vec<u8> {
    let alphabet: Vec<u8> = (1u8..=0x7F).filter(|&c| c != b'/').collect();
    let base = alphabet.len() as u64;
    let mut out = vec![0u8; 4];
    let mut x = k;
    for i in (0..4).rev() {
        out[i] = alphabet[(x % base) as usize];
        x /= base;
    }
    out
}

/// I2 (P10) : dossier forgé de `fanout²` feuilles de 290 entrées, toutes
/// vers l'objet 16, taille annoncée au plus haut permis (65 536 entrées).
/// v1 : `check` gardait chaque
/// nom. v2 : flux, la deuxième entrée vers un même objet est refusée et la
/// mémoire ne dépend pas du nombre d'entrées.
#[test]
#[cfg_attr(miri, ignore)]
fn i2_forged_wide_directory_is_bounded() {
    let fanout = 40u64;
    let n = 4096;
    let mut dev = base(n);
    let free = first_free(&sb(&dev));
    let per_leaf = 4064 / 15;
    let mut next = free;
    let mut k = 0u64;
    let mut level1 = Vec::new();
    for _ in 0..fanout {
        let mut children = Vec::new();
        for _ in 0..fanout {
            let entries: Vec<_> = (0..per_leaf)
                .map(|_| {
                    let e = DirEntry {
                        name: name4(k),
                        object: 16,
                        kind: ObjectKind::File,
                    };
                    k += 1;
                    e
                })
                .collect();
            let key = entries[0].name.clone();
            put(
                &mut dev,
                next,
                &DirNode::Leaf(entries).encode(2, 1, 0).unwrap(),
            );
            children.push((key, ptr_to(&dev, next, BlockKind::DirTree, 0)));
            next += 1;
        }
        let key = children[0].0.clone();
        put(
            &mut dev,
            next,
            &DirNode::Inner(children).encode(2, 1, 1).unwrap(),
        );
        level1.push((key, ptr_to(&dev, next, BlockKind::DirTree, 1)));
        next += 1;
    }
    put(
        &mut dev,
        next,
        &DirNode::Inner(level1).encode(2, 1, 2).unwrap(),
    );
    let mut root = get_node(&dev, 2);
    root.size = ardoise_format::MAX_DIR_ENTRIES;
    assert!(k > root.size);
    root.content = NodeContent::Directory(Some(ptr_to(&dev, next, BlockKind::DirTree, 2)));
    set_node(&mut dev, &root);
    mark_used(&mut dev, free..=next);
    let r = run_check(&dev);
    assert_bounded(&dev, &r);
    assert!(r.memory < 1 << 20, "{} octets pour {k} entrées", r.memory);
    // La lecture paginée, elle, reste bornée par son budget.
    let fs = Filesystem::mount(&dev).unwrap();
    assert_eq!(
        fs.list(2, None, 1024, &mut Budget::new(1 << 20))
            .unwrap()
            .len(),
        1024
    );
}
