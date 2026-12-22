//! Blocs du format v2 : superbloc, en-tête, nœud d'objet, radix, carte,
//! arbres B+. Aller-retour et refus de chaque règle.

use ardoise_format::crc32c::crc32c;
use ardoise_format::*;

const TOTAL: u64 = 1000;

fn p(block: u64, kind: BlockKind, level: u8) -> Pointer {
    Pointer {
        block,
        birth: 3,
        checksum: 7,
        kind,
        level,
    }
}

fn sb() -> Superblock {
    Superblock {
        incompat: 0,
        mirror: false,
        ro_compat: 0,
        compat: 0,
        total_blocks: TOTAL,
        generation: 4,
        uuid: [9; 16],
        object_table: p(10, BlockKind::ObjectTable, 0),
        space_map: p(11, BlockKind::SpaceMap, 0),
        next_object: 16,
        commit_time: 123,
        reserved_blocks: 125,
        used_blocks: 20,
    }
}

// ---------------------------------------------------------------- superbloc

#[test]
fn superblock_round_trip_layout_and_positions() {
    let s = sb();
    let b = s.encode().unwrap();
    assert_eq!(&b[0..8], b"ARDOISE\0");
    assert_eq!(&b[8..10], &2u16.to_le_bytes());
    assert_eq!(b[10], 1);
    assert_eq!(b[11], 0);
    assert_eq!(b[12], 0);
    assert_eq!(b[13], 1);
    assert_eq!(&b[16..20], &4096u32.to_le_bytes());
    assert_eq!(&b[20..32], &[0; 12]);
    assert_eq!(&b[32..40], &TOTAL.to_le_bytes());
    assert_eq!(&b[40..48], &4u64.to_le_bytes());
    assert_eq!(&b[48..64], &[9; 16]);
    assert_eq!(&b[64..72], &10u64.to_le_bytes());
    assert_eq!(&b[96..104], &11u64.to_le_bytes());
    assert_eq!(&b[128..136], &16u64.to_le_bytes());
    assert_eq!(&b[136..144], &123u64.to_le_bytes());
    assert_eq!(&b[144..152], &125u64.to_le_bytes());
    assert_eq!(&b[152..160], &20u64.to_le_bytes());
    let sum = crc32c(&b[..4088]);
    assert_eq!(&b[4088..4096], &u64::from(sum).to_le_bytes());
    assert_eq!(s.location(), 0);
    assert_eq!(Superblock::decode(&b, 0, TOTAL), Ok(s));
    // Mauvaise position : case ou copie.
    assert_eq!(Superblock::decode(&b, 1, TOTAL), Err(FormatError::BadSlot));
    assert_eq!(
        Superblock::decode(&b, 998, TOTAL),
        Err(FormatError::BadCopy)
    );
    assert_eq!(Superblock::decode(&b, 5, TOTAL), Err(FormatError::BadSlot));
    let mut m = s;
    m.mirror = true;
    m.generation = 5;
    assert_eq!(m.location(), 999);
    let bm = m.encode().unwrap();
    assert_eq!(Superblock::decode(&bm, 999, TOTAL), Ok(m));
    assert_eq!(Superblock::decode(&bm, 1, TOTAL), Err(FormatError::BadCopy));
}

#[test]
fn volume_may_be_smaller_than_its_partition() {
    // Partition agrandie : les miroirs restent aux deux derniers blocs du
    // volume, que la copie situe elle-même.
    let s = sb();
    let b = s.encode().unwrap();
    assert_eq!(Superblock::decode(&b, 0, TOTAL + 1), Ok(s));
    assert_eq!(Superblock::decode(&b, 0, 1 << 40), Ok(s));
    assert_eq!(
        Superblock::decode(&b, 0, TOTAL - 1),
        Err(FormatError::BadVolumeSize)
    );
    let m = Superblock {
        mirror: true,
        generation: 5,
        ..s
    };
    let bm = m.encode().unwrap();
    assert_eq!(Superblock::decode(&bm, 999, TOTAL + 8), Ok(m));
    assert_eq!(
        Superblock::decode(&bm, TOTAL + 7, TOTAL + 8),
        Err(FormatError::BadSlot)
    );
}

#[test]
fn feature_flags() {
    // Compatibles : ignorées et conservées. Lecture seule : lisible, pas
    // inscriptible. Incompatibles : aucune connue, toute la copie refusée.
    let s = Superblock {
        compat: 0x8000_0001,
        ro_compat: 0,
        ..sb()
    };
    let b = s.encode().unwrap();
    let d = Superblock::decode(&b, 0, TOTAL).unwrap();
    assert_eq!(d.compat, 0x8000_0001);
    assert!(!d.read_only_features());
    let r = Superblock {
        ro_compat: 4,
        ..sb()
    };
    let d = Superblock::decode(&r.encode().unwrap(), 0, TOTAL).unwrap();
    assert_eq!(d.ro_compat, 4);
    assert!(d.read_only_features());
    // Connues : le chiffrement (0.19.0) et les dates (0.20.0).
    assert_eq!(KNOWN_INCOMPAT, INCOMPAT_ENCRYPTION | INCOMPAT_DATES);
    assert_eq!(INCOMPAT_ENCRYPTION, 1);
    assert_eq!(INCOMPAT_DATES, 2);
    // Seule connue : les objets comptés par domaine (0.18.0).
    assert_eq!(KNOWN_RO_COMPAT, RO_COMPAT_OBJECT_COUNTS);
    assert_eq!(RO_COMPAT_OBJECT_COUNTS, 1);
    let known = Superblock {
        ro_compat: RO_COMPAT_OBJECT_COUNTS,
        ..sb()
    };
    let d = Superblock::decode(&known.encode().unwrap(), 0, TOTAL).unwrap();
    assert!(!d.read_only_features());
}

#[test]
fn a_block_says_its_generation_only_under_the_ardoise_mark() {
    let mut b = sb().encode().unwrap();
    assert_eq!(claimed_generation(&b), Some(4));
    // Ni la somme ni les règles ne comptent : un superbloc à demi écrit
    // répond encore.
    b[512..].fill(0xA5);
    assert_eq!(claimed_generation(&b), Some(4));
    b[40..48].copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(claimed_generation(&b), Some(0x0102_0304_0506_0708));
    // Sans la marque entière, rien.
    for i in 0..8 {
        let mut other = b;
        other[i] ^= 1;
        assert_eq!(claimed_generation(&other), None, "octet {i}");
    }
    assert_eq!(claimed_generation(&[0u8; 4096]), None);
}

#[test]
fn superblock_refuses_each_rule() {
    let good = sb().encode().unwrap();
    let resum = |mut b: Block| {
        let sum = crc32c(&b[..4088]);
        b[4088..4096].copy_from_slice(&u64::from(sum).to_le_bytes());
        b
    };
    let set = |off: usize, bytes: &[u8]| {
        let mut b = good;
        b[off..off + bytes.len()].copy_from_slice(bytes);
        resum(b)
    };
    let dec = |b: &Block| Superblock::decode(b, 0, TOTAL);
    // Somme fausse (sans recalcul).
    let mut b = good;
    b[100] ^= 1;
    assert_eq!(dec(&b), Err(FormatError::BadSuperblockChecksum));
    let mut b = good;
    b[4092] = 1;
    assert!(dec(&b).is_err());
    assert_eq!(dec(&set(0, b"ARDOISE\x01")), Err(FormatError::BadMagic));
    for v in [0u16, 1, 3, u16::MAX] {
        assert_eq!(
            dec(&set(8, &v.to_le_bytes())),
            Err(FormatError::BadVersion),
            "version {v}"
        );
    }
    assert_eq!(dec(&set(10, &[2])), Err(FormatError::BadChecksumAlgorithm));
    assert_eq!(dec(&set(13, &[2])), Err(FormatError::BadMetadataCopies));
    assert_eq!(dec(&set(14, &[1])), Err(FormatError::NonZeroReserved));
    assert_eq!(
        dec(&set(16, &512u32.to_le_bytes())),
        Err(FormatError::BadBlockSize)
    );
    for bit in 2..32 {
        assert_eq!(
            dec(&set(20, &(1u32 << bit).to_le_bytes())),
            Err(FormatError::UnknownFeatures),
            "bit {bit}"
        );
    }
    assert_eq!(
        dec(&set(32, &1001u64.to_le_bytes())),
        Err(FormatError::BadVolumeSize)
    );
    assert_eq!(
        dec(&set(40, &0u64.to_le_bytes())),
        Err(FormatError::BadGeneration)
    );
    assert_eq!(
        dec(&set(128, &15u64.to_le_bytes())),
        Err(FormatError::BadNextObject)
    );
    // Radix de hauteur 1 : 127 identifiants.
    assert!(dec(&set(128, &127u64.to_le_bytes())).is_ok());
    assert_eq!(
        dec(&set(128, &128u64.to_le_bytes())),
        Err(FormatError::BadNextObject)
    );
    assert!(dec(&set(144, &500u64.to_le_bytes())).is_ok());
    assert_eq!(
        dec(&set(144, &501u64.to_le_bytes())),
        Err(FormatError::BadReservedBlocks)
    );
    assert!(dec(&set(152, &1000u64.to_le_bytes())).is_ok());
    assert_eq!(
        dec(&set(152, &1001u64.to_le_bytes())),
        Err(FormatError::BadUsedBlocks)
    );
    assert_eq!(dec(&set(160, &[1])), Err(FormatError::NonZeroReserved));
    assert_eq!(dec(&set(4087, &[1])), Err(FormatError::NonZeroReserved));
    // Pointeurs racines : nul, genre, naissance future, hors volume.
    assert_eq!(dec(&set(64, &[0; 32])), Err(FormatError::MissingPointer));
    assert_eq!(dec(&set(96, &[0; 32])), Err(FormatError::MissingPointer));
    assert_eq!(dec(&set(88, &[6])), Err(FormatError::BadKind));
    assert_eq!(
        dec(&set(72, &5u64.to_le_bytes())),
        Err(FormatError::BadBirth)
    );
    assert_eq!(
        dec(&set(64, &999u64.to_le_bytes())),
        Err(FormatError::PointerOutOfVolume)
    );
    assert_eq!(dec(&set(89, &[7])), Err(FormatError::BadLevel));
}

#[test]
fn superblock_volume_size_bounds() {
    let mut s = sb();
    s.total_blocks = MIN_VOLUME_BLOCKS;
    s.reserved_blocks = 0;
    s.object_table.block = 2;
    s.space_map.block = 3;
    let b = s.encode().unwrap();
    assert!(Superblock::decode(&b, 0, MIN_VOLUME_BLOCKS).is_ok());
    s.total_blocks = MIN_VOLUME_BLOCKS - 1;
    assert_eq!(s.encode(), Err(FormatError::BadVolumeSize));
    s.total_blocks = MAX_VOLUME_BLOCKS + 1;
    assert_eq!(s.encode(), Err(FormatError::BadVolumeSize));
}

#[test]
fn space_map_must_cover_the_volume() {
    // Hauteur 1 : 127 × 32 512 blocs.
    let mut s = sb();
    s.total_blocks = 127 * 32512;
    assert!(s.encode().is_ok());
    s.total_blocks = 127 * 32512 + 1;
    assert_eq!(s.encode(), Err(FormatError::BadLevel));
    s.space_map.level = 1;
    assert!(s.encode().is_ok());
}

// ---------------------------------------------------------------- en-tête

#[test]
fn header_round_trip_and_pointer_agreement() {
    let h = NodeHeader {
        kind: BlockKind::DirTree,
        level: 2,
        count: 5,
        object: 77,
        generation: 3,
    };
    let mut b = [0u8; BLOCK_SIZE];
    h.write(&mut b).unwrap();
    assert_eq!(b[0], 5);
    assert_eq!(b[1], 2);
    assert_eq!(&b[4..8], &5u32.to_le_bytes());
    assert_eq!(&b[8..16], &77u64.to_le_bytes());
    assert_eq!(NodeHeader::read(&b), Ok(h));
    let ptr = p(10, BlockKind::DirTree, 2);
    assert_eq!(h.check(&ptr, 77), Ok(()));
    assert_eq!(h.check(&ptr, 78), Err(FormatError::HeaderMismatch));
    let mut q = ptr;
    q.level = 1;
    assert_eq!(h.check(&q, 77), Err(FormatError::HeaderMismatch));
    q = ptr;
    q.birth = 2;
    assert_eq!(h.check(&q, 77), Err(FormatError::HeaderMismatch));
    q = ptr;
    q.kind = BlockKind::ExtentTree;
    assert_eq!(h.check(&q, 77), Err(FormatError::HeaderMismatch));
    for off in (2..4).chain(24..32) {
        let mut b2 = b;
        b2[off] = 1;
        assert_eq!(
            NodeHeader::read(&b2),
            Err(FormatError::NonZeroReserved),
            "octet {off}"
        );
    }
    let mut b2 = b;
    b2[0] = 9;
    assert_eq!(NodeHeader::read(&b2), Err(FormatError::BadKind));
}

// ---------------------------------------------------------------- nœud d'objet

fn file_node(size: u64, content: NodeContent) -> ObjectNode {
    ObjectNode {
        dated: false,
        object_nonce: None,
        id: 20,
        generation: 3,
        kind: ObjectKind::File,
        domain: 0,
        size,
        created: 5,
        modified: 6,
        parent: 2,
        blocks: 1,
        content,
    }
}

fn e(logical: u32, length: u16, physical: u64) -> Extent {
    Extent {
        seal: None,
        logical,
        length,
        physical,
        birth: 3,
        checksum: 1,
    }
}

#[test]
fn object_node_inline_round_trip() {
    let n = file_node(5, NodeContent::Inline(b"hello".to_vec()));
    let b = n.encode().unwrap();
    assert_eq!(b[32], 1);
    assert_eq!(b[33], 0);
    assert_eq!(&b[96..101], b"hello");
    assert_eq!(ObjectNode::decode(&b), Ok(n));
    let full = file_node(3072, NodeContent::Inline(vec![7; 3072]));
    assert_eq!(ObjectNode::decode(&full.encode().unwrap()), Ok(full));
    let over = file_node(3073, NodeContent::Inline(vec![7; 3073]));
    assert_eq!(over.encode(), Err(FormatError::BadSize));
    // Octet non nul après les données en ligne.
    let mut b2 = b;
    b2[101] = 1;
    assert_eq!(ObjectNode::decode(&b2), Err(FormatError::NonZeroReserved));
}

#[test]
fn object_node_extents_rules() {
    let n = file_node(
        3 * 4096,
        NodeContent::Extents(vec![e(0, 1, 10), e(2, 1, 12)]),
    );
    let b = n.encode().unwrap();
    assert_eq!(&b[4..8], &2u32.to_le_bytes());
    assert_eq!(ObjectNode::decode(&b), Ok(n));
    // Chevauchement, désordre, au-delà de la taille.
    let bad = file_node(
        3 * 4096,
        NodeContent::Extents(vec![e(0, 2, 10), e(1, 1, 20)]),
    );
    assert_eq!(bad.encode(), Err(FormatError::ExtentsOverlap));
    let bad = file_node(
        3 * 4096,
        NodeContent::Extents(vec![e(2, 1, 10), e(0, 1, 20)]),
    );
    assert_eq!(bad.encode(), Err(FormatError::ExtentsOverlap));
    let edge = file_node(2 * 4096 + 1, NodeContent::Extents(vec![e(0, 3, 10)]));
    assert!(edge.encode().is_ok());
    let bad = file_node(2 * 4096, NodeContent::Extents(vec![e(0, 3, 10)]));
    assert_eq!(bad.encode(), Err(FormatError::ExtentBeyondSize));
    // Taille en ligne avec un rangement d'étendues.
    let bad = file_node(3072, NodeContent::Extents(vec![]));
    assert_eq!(bad.encode(), Err(FormatError::BadSize));
    // 96 étendues : oui ; 97 : non.
    let many: Vec<Extent> = (0..96).map(|i| e(i, 1, 100 + u64::from(i))).collect();
    let ok = file_node(96 * 4096, NodeContent::Extents(many.clone()));
    assert_eq!(ObjectNode::decode(&ok.encode().unwrap()), Ok(ok));
    let mut more = many;
    more.push(e(96, 1, 500));
    let bad = file_node(97 * 4096, NodeContent::Extents(more));
    assert_eq!(bad.encode(), Err(FormatError::BadEntryCount));
    // Nombre d'entrées de l'en-tête menteur.
    let mut b2 = b;
    b2[4] = 3;
    assert!(ObjectNode::decode(&b2).is_err());
    // Taille de fichier au-delà de 2³² blocs.
    let bad = file_node(MAX_FILE_BLOCKS * 4096 + 1, NodeContent::Extents(vec![]));
    assert_eq!(bad.encode(), Err(FormatError::BadSize));
}

#[test]
fn object_node_tree_and_directory_rules() {
    let t = file_node(
        1 << 30,
        NodeContent::ExtentTree(p(50, BlockKind::ExtentTree, 1)),
    );
    assert_eq!(ObjectNode::decode(&t.encode().unwrap()), Ok(t.clone()));
    let bad = file_node(
        1 << 30,
        NodeContent::ExtentTree(p(50, BlockKind::DirTree, 1)),
    );
    assert_eq!(bad.encode(), Err(FormatError::BadKind));
    let bad = file_node(
        1 << 30,
        NodeContent::ExtentTree(p(50, BlockKind::ExtentTree, 8)),
    );
    assert_eq!(bad.encode(), Err(FormatError::BadLevel));
    let mut d = file_node(0, NodeContent::Directory(None));
    d.kind = ObjectKind::Directory;
    assert_eq!(ObjectNode::decode(&d.encode().unwrap()), Ok(d.clone()));
    d.size = 1;
    assert_eq!(d.encode(), Err(FormatError::BadSize));
    d.content = NodeContent::Directory(Some(p(60, BlockKind::DirTree, 0)));
    assert!(d.encode().is_ok());
    d.size = 0;
    assert_eq!(d.encode(), Err(FormatError::BadSize));
    d.size = 65536;
    assert!(d.encode().is_ok());
    d.size = 65537;
    assert_eq!(d.encode(), Err(FormatError::BadSize));
    // Un fichier ne se range pas en dossier, ni l'inverse.
    let bad = file_node(0, NodeContent::Directory(None));
    assert_eq!(bad.encode(), Err(FormatError::BadStorage));
    let mut bad = file_node(0, NodeContent::Inline(vec![]));
    bad.kind = ObjectKind::Directory;
    assert_eq!(bad.encode(), Err(FormatError::BadStorage));
    // Copie sur écriture : rien de ce que le nœud désigne n'est plus jeune
    // que lui (racine d'arbre, étendue).
    let mut young = t.clone();
    young.generation = 2;
    assert_eq!(young.encode(), Err(FormatError::BadBirth));
    let mut young = file_node(4096 * 4, NodeContent::Extents(vec![e(0, 1, 100)]));
    assert!(young.encode().is_ok());
    young.generation = 2;
    assert_eq!(young.encode(), Err(FormatError::BadBirth));
    let mut young = d.clone();
    young.generation = 2;
    assert_eq!(young.encode(), Err(FormatError::BadBirth));
}

#[test]
fn object_node_identity_rules() {
    let base = file_node(0, NodeContent::Inline(vec![]));
    let mut n = base.clone();
    n.modified = 4;
    assert_eq!(n.encode(), Err(FormatError::BadTimes));
    for id in [0u64, 3, 15, OBJECT_ID_LIMIT] {
        let mut n = base.clone();
        n.id = id;
        assert_eq!(n.encode(), Err(FormatError::BadObjectId), "objet {id}");
    }
    let mut n = base.clone();
    n.id = OBJECT_ID_LIMIT - 1;
    assert!(n.encode().is_ok());
    for parent in [0u64, 1, 3, 15, 20] {
        let mut n = base.clone();
        n.parent = parent;
        assert_eq!(n.encode(), Err(FormatError::BadParent), "parent {parent}");
    }
    // Racine : dossier, parent 0, domaine 0.
    let mut r = base.clone();
    r.id = OBJ_ROOT;
    r.kind = ObjectKind::Directory;
    r.parent = 0;
    r.content = NodeContent::Directory(None);
    assert!(r.encode().is_ok());
    let mut r2 = r.clone();
    r2.parent = 2;
    assert_eq!(r2.encode(), Err(FormatError::BadParent));
    let mut r2 = r.clone();
    r2.kind = ObjectKind::File;
    r2.content = NodeContent::Inline(vec![]);
    assert_eq!(r2.encode(), Err(FormatError::BadObjectKind));
    let mut r2 = r;
    r2.domain = 1;
    assert_eq!(r2.encode(), Err(FormatError::BadObjectKind));
    // Table des domaines : multiple de 128, au moins 128.
    let mut t = base.clone();
    t.id = OBJ_DOMAINS;
    t.kind = ObjectKind::DomainTable;
    t.parent = 0;
    t.size = 128;
    t.content = NodeContent::Inline(vec![0; 128]);
    assert!(t.encode().is_ok());
    for bad in [32usize, 127, 129, 160] {
        t.size = bad as u64;
        t.content = NodeContent::Inline(vec![0; bad]);
        assert_eq!(t.encode(), Err(FormatError::BadSize), "{bad}");
    }
    t.size = 33;
    t.content = NodeContent::Inline(vec![0; 33]);
    assert_eq!(t.encode(), Err(FormatError::BadSize));
    t.size = 0;
    t.content = NodeContent::Inline(vec![]);
    assert_eq!(t.encode(), Err(FormatError::BadSize));
    // Blocs comptés : au moins le nœud.
    let mut n = base.clone();
    n.blocks = 0;
    assert_eq!(n.encode(), Err(FormatError::BadSize));
    // Réservés et drapeaux.
    let b = base.encode().unwrap();
    for off in (34..36).chain(80..96).chain([3168, 4095]) {
        let mut b2 = b;
        b2[off] = 1;
        assert!(ObjectNode::decode(&b2).is_err(), "octet {off}");
    }
    let mut b2 = b;
    b2[33] = 4;
    assert_eq!(ObjectNode::decode(&b2), Err(FormatError::BadStorage));
    let mut b2 = b;
    b2[1] = 1;
    assert_eq!(ObjectNode::decode(&b2), Err(FormatError::BadLevel));
}

// ---------------------------------------------------------------- radix, carte

fn object_ptr(block: u64) -> Pointer {
    Pointer {
        block,
        birth: 2,
        checksum: 7,
        kind: BlockKind::ObjectNode,
        level: 0,
    }
}

#[test]
fn radix_block_round_trip_layout_and_digits() {
    let mut entries = vec![None; 127];
    entries[0] = Some(object_ptr(5));
    entries[126] = Some(object_ptr(6));
    let b = encode_radix(&entries, BlockKind::ObjectTable, 0, 254, 3).unwrap();
    // En-tête : genre, niveau, nombre, position, génération.
    assert_eq!(b[0], 2);
    assert_eq!(b[1], 0);
    assert_eq!(&b[4..8], &2u32.to_le_bytes());
    assert_eq!(&b[8..16], &254u64.to_le_bytes());
    assert_eq!(&b[16..24], &3u64.to_le_bytes());
    assert_eq!(&b[32..40], &5u64.to_le_bytes());
    assert_eq!(&b[32 + 126 * 32..32 + 126 * 32 + 8], &6u64.to_le_bytes());
    for (i, want) in entries.iter().enumerate() {
        assert_eq!(radix_entry(&b, i as u64), Ok(*want));
    }
    assert_eq!(radix_entry(&b, 127), Err(FormatError::Truncated));
    assert_eq!(
        encode_radix(&vec![None; 128], BlockKind::ObjectTable, 0, 0, 3),
        Err(FormatError::NodeOverflow)
    );
    assert_eq!(
        encode_radix(&vec![None; 127], BlockKind::ObjectTable, 0, 0, 3),
        Err(FormatError::BadEntryCount)
    );
    assert_eq!(radix_digit(5 * 127 + 3, 0), 3);
    assert_eq!(radix_digit(5 * 127 + 3, 1), 5);
    assert_eq!(radix_digit(u64::MAX, 6), (u64::MAX / 127u64.pow(6)) % 127);
    assert_eq!(radix_digit(u64::MAX, 10), 0);
    assert_eq!(radix_capacity(1), 127);
    assert_eq!(radix_capacity(7), 127u64.pow(7));
    assert!(radix_capacity(7) > OBJECT_ID_LIMIT);
    assert!(radix_capacity(6) < OBJECT_ID_LIMIT);
    assert_eq!(radix_capacity(10), u64::MAX);
    assert_eq!(radix_height_for(1), 1);
    assert_eq!(radix_height_for(127), 1);
    assert_eq!(radix_height_for(128), 2);
    assert_eq!(radix_height_for(OBJECT_ID_LIMIT), 7);
}

#[test]
fn radix_block_is_bound_to_its_position() {
    let mut entries = vec![None; 127];
    entries[3] = Some(object_ptr(5));
    let b = encode_radix(&entries, BlockKind::ObjectTable, 0, 127, 3).unwrap();
    let ptr = Pointer {
        block: 40,
        birth: 3,
        checksum: crc32c(&b),
        kind: BlockKind::ObjectTable,
        level: 0,
    };
    assert_eq!(check_radix(&b, &ptr, 127), Ok(()));
    // Le même bloc à une autre place, ou désigné comme un autre niveau, un
    // autre genre, une autre naissance : refusé.
    assert_eq!(check_radix(&b, &ptr, 0), Err(FormatError::HeaderMismatch));
    assert_eq!(check_radix(&b, &ptr, 254), Err(FormatError::HeaderMismatch));
    for q in [
        Pointer { level: 1, ..ptr },
        Pointer {
            kind: BlockKind::SpaceMap,
            ..ptr
        },
        Pointer { birth: 4, ..ptr },
    ] {
        assert_eq!(check_radix(&b, &q, 127), Err(FormatError::HeaderMismatch));
    }
    // Nombre d'entrées faux, entrée plus jeune que le bloc, de mauvais
    // genre ou niveau.
    let mut c = b;
    c[4] = 2;
    assert_eq!(check_radix(&c, &ptr, 127), Err(FormatError::BadEntryCount));
    let young = Pointer {
        birth: 4,
        ..object_ptr(5)
    };
    let mut c = b;
    c[32 + 3 * 32..32 + 4 * 32].copy_from_slice(&Pointer::encode(Some(&young)));
    assert_eq!(check_radix(&c, &ptr, 127), Err(FormatError::BadBirth));
    let wrong = Pointer {
        kind: BlockKind::DirTree,
        ..object_ptr(5)
    };
    c[32 + 3 * 32..32 + 4 * 32].copy_from_slice(&Pointer::encode(Some(&wrong)));
    assert_eq!(check_radix(&c, &ptr, 127), Err(FormatError::BadKind));
    let deep = Pointer {
        level: 1,
        ..object_ptr(5)
    };
    c[32 + 3 * 32..32 + 4 * 32].copy_from_slice(&Pointer::encode(Some(&deep)));
    assert_eq!(check_radix(&c, &ptr, 127), Err(FormatError::BadLevel));
    // Bloc vide.
    let mut c = b;
    c[32 + 3 * 32..32 + 4 * 32].fill(0);
    c[4] = 0;
    assert_eq!(check_radix(&c, &ptr, 127), Err(FormatError::BadEntryCount));
    // Niveau 1 : enfants de genre radix et de niveau 0.
    let inner_child = Pointer {
        block: 9,
        birth: 1,
        checksum: 0,
        kind: BlockKind::ObjectTable,
        level: 0,
    };
    let mut e1 = vec![None; 127];
    e1[1] = Some(inner_child);
    let b1 = encode_radix(&e1, BlockKind::ObjectTable, 1, 0, 3).unwrap();
    let p1 = Pointer { level: 1, ..ptr };
    assert_eq!(check_radix(&b1, &p1, 0), Ok(()));
    assert_eq!(
        encode_radix(&e1, BlockKind::ObjectTable, 0, 0, 3),
        Err(FormatError::BadKind)
    );
    assert_eq!(
        encode_radix(&e1, BlockKind::DirTree, 1, 0, 3),
        Err(FormatError::BadKind)
    );
}

#[test]
fn bitmap_bits_after_the_header() {
    let mut b = [0u8; BLOCK_SIZE];
    bitmap_set(&mut b, 0, true);
    bitmap_set(&mut b, 9, true);
    bitmap_set(&mut b, 32511, true);
    assert_eq!(b[32], 1);
    assert_eq!(b[33], 2);
    assert_eq!(b[4095], 0x80);
    assert!(bitmap_get(&b, 9));
    assert!(!bitmap_get(&b, 10));
    assert!(!bitmap_get(&b, 32512));
    bitmap_set(&mut b, 32512, true);
    assert_eq!(bitmap_count(&b), 3);
    bitmap_set(&mut b, 9, false);
    assert_eq!(bitmap_count(&b), 2);
    seal_bitmap(&mut b, 7, 3).unwrap();
    assert_eq!(b[0], 7);
    assert_eq!(&b[4..8], &2u32.to_le_bytes());
    assert_eq!(&b[8..16], &7u64.to_le_bytes());
    assert_eq!(bitmap_count(&b), 2);
    let ptr = Pointer {
        block: 50,
        birth: 3,
        checksum: crc32c(&b),
        kind: BlockKind::Bitmap,
        level: 0,
    };
    assert_eq!(check_bitmap(&b, &ptr, 7), Ok(()));
    assert_eq!(check_bitmap(&b, &ptr, 8), Err(FormatError::HeaderMismatch));
    let mut c = b;
    bitmap_set(&mut c, 5, true);
    assert_eq!(check_bitmap(&c, &ptr, 7), Err(FormatError::BadEntryCount));
    let mut z = [0u8; BLOCK_SIZE];
    assert_eq!(seal_bitmap(&mut z, 0, 3), Err(FormatError::BadEntryCount));
}

// ---------------------------------------------------------------- arbres B+

#[test]
fn extent_tree_nodes() {
    let leaf = ExtentNode::Leaf((0..127).map(|i| e(i * 2, 1, 100 + u64::from(i))).collect());
    let b = leaf.encode(40, 3, 0).unwrap();
    let (h, n) = ExtentNode::decode(&b).unwrap();
    assert_eq!((h.count, h.level, h.object), (127, 0, 40));
    assert_eq!(n, leaf);
    let too_many = ExtentNode::Leaf((0..128).map(|i| e(i, 1, 100)).collect());
    assert_eq!(too_many.encode(40, 3, 0), Err(FormatError::NodeOverflow));
    let overlap = ExtentNode::Leaf(vec![e(0, 2, 10), e(1, 1, 12)]);
    assert_eq!(overlap.encode(40, 3, 0), Err(FormatError::ExtentsOverlap));
    assert_eq!(
        ExtentNode::Leaf(vec![]).encode(40, 3, 0),
        Err(FormatError::BadEntryCount)
    );
    let inner = ExtentNode::Inner(vec![
        (0, p(10, BlockKind::ExtentTree, 0)),
        (500, p(11, BlockKind::ExtentTree, 0)),
    ]);
    let b = inner.encode(40, 3, 1).unwrap();
    assert_eq!(ExtentNode::decode(&b).unwrap().1, inner);
    // Enfant de mauvais niveau, clés non croissantes.
    assert_eq!(inner.encode(40, 3, 2), Err(FormatError::BadLevel));
    let bad = ExtentNode::Inner(vec![
        (5, p(10, BlockKind::ExtentTree, 0)),
        (5, p(11, BlockKind::ExtentTree, 0)),
    ]);
    assert_eq!(bad.encode(40, 3, 1), Err(FormatError::KeysOutOfOrder));
    assert_eq!(inner.encode(40, 3, 8), Err(FormatError::BadLevel));
    let full = ExtentNode::Inner(
        (0..101)
            .map(|i| (i, p(10, BlockKind::ExtentTree, 0)))
            .collect(),
    );
    assert!(full.encode(40, 3, 1).is_ok());
    let over = ExtentNode::Inner(
        (0..102)
            .map(|i| (i, p(10, BlockKind::ExtentTree, 0)))
            .collect(),
    );
    assert_eq!(over.encode(40, 3, 1), Err(FormatError::NodeOverflow));
    // Un nœud interne d'un seul enfant : un niveau de trop.
    let single = ExtentNode::Inner(vec![(0, p(10, BlockKind::ExtentTree, 0))]);
    assert_eq!(single.encode(40, 3, 1), Err(FormatError::BadEntryCount));
    // Copie sur écriture : enfant ou étendue plus jeune que le nœud.
    assert_eq!(inner.encode(40, 2, 1), Err(FormatError::BadBirth));
    let young = ExtentNode::Leaf(vec![Extent {
        birth: 4,
        ..e(0, 1, 100)
    }]);
    assert_eq!(young.encode(40, 3, 0), Err(FormatError::BadBirth));
    assert!(young.encode(40, 4, 0).is_ok());
}

fn entry(name: &str, object: u64) -> DirEntry {
    DirEntry {
        name: name.as_bytes().to_vec(),
        object,
        kind: ObjectKind::File,
    }
}

#[test]
fn dir_tree_nodes() {
    let leaf = DirNode::Leaf(vec![entry("a", 16), entry("b", 17), entry("ba", 18)]);
    let b = leaf.encode(2, 3, 0).unwrap();
    assert_eq!(&b[32..40], &16u64.to_le_bytes());
    assert_eq!(b[40], 1);
    assert_eq!(&b[41..43], &1u16.to_le_bytes());
    assert_eq!(b[43], b'a');
    let (h, n) = DirNode::decode(&b).unwrap();
    assert_eq!(h.count, 3);
    assert_eq!(n, leaf);
    // Ordre, doublons, nom invalide, objet réservé, genre.
    let bad = DirNode::Leaf(vec![entry("b", 16), entry("a", 17)]);
    assert_eq!(bad.encode(2, 3, 0), Err(FormatError::KeysOutOfOrder));
    let bad = DirNode::Leaf(vec![entry("a", 16), entry("a", 17)]);
    assert_eq!(bad.encode(2, 3, 0), Err(FormatError::KeysOutOfOrder));
    let bad = DirNode::Leaf(vec![entry("..", 16)]);
    assert_eq!(bad.encode(2, 3, 0), Err(FormatError::BadName));
    let bad = DirNode::Leaf(vec![entry("a", 15)]);
    assert_eq!(bad.encode(2, 3, 0), Err(FormatError::BadObjectId));
    let mut x = entry("a", 16);
    x.kind = ObjectKind::DomainTable;
    assert_eq!(
        DirNode::Leaf(vec![x]).encode(2, 3, 0),
        Err(FormatError::BadObjectKind)
    );
    // Octet de queue non nul.
    let mut b2 = b;
    b2[4000] = 1;
    assert_eq!(DirNode::decode(&b2), Err(FormatError::NonZeroReserved));
    // Nombre d'entrées menteur : plus grand que ce qui est écrit.
    let mut b2 = b;
    b2[4] = 4;
    assert!(DirNode::decode(&b2).is_err());
    // Noms de 255 octets : 15 par feuille (265 octets chacun), pas 16.
    let long = |i: u8| {
        let mut n = vec![b'a'; 254];
        n.push(b'a' + i);
        DirEntry {
            name: n,
            object: 16,
            kind: ObjectKind::Directory,
        }
    };
    assert!(
        DirNode::Leaf((0..15).map(long).collect())
            .encode(2, 3, 0)
            .is_ok()
    );
    assert_eq!(
        DirNode::Leaf((0..16).map(long).collect()).encode(2, 3, 0),
        Err(FormatError::NodeOverflow)
    );
    let inner = DirNode::Inner(vec![
        (b"a".to_vec(), p(10, BlockKind::DirTree, 1)),
        (b"m".to_vec(), p(11, BlockKind::DirTree, 1)),
    ]);
    let b = inner.encode(2, 3, 2).unwrap();
    assert_eq!(DirNode::decode(&b).unwrap().1, inner);
    assert_eq!(inner.encode(2, 3, 1), Err(FormatError::BadLevel));
    assert_eq!(inner.encode(2, 2, 2), Err(FormatError::BadBirth));
    let single = DirNode::Inner(vec![(b"a".to_vec(), p(10, BlockKind::DirTree, 1))]);
    assert_eq!(single.encode(2, 3, 2), Err(FormatError::BadEntryCount));
}

// ---------------------------------------------------------------- réservé au chiffrement

/// Champs du chiffrement authentifié (conception 5.13, occupés en
/// 0.19.0) : le bit `ENCRYPTION` est connu, tout autre refusé ; un nœud
/// chiffré exige un nonce non nul, un nonce sans drapeau est refusé.
#[test]
fn encryption_fields_are_checked() {
    // Superbloc : fonction incompatible 0 = ENCRYPTION, connue ; 2 ne
    // l'est pas (1 : les dates, 0.20.0).
    let mut b = sb().encode().unwrap();
    for (byte, ok) in [(1u8, true), (4, false)] {
        b[20] = byte;
        let sum = crc32c(&b[..4088]);
        b[4088..4096].copy_from_slice(&u64::from(sum).to_le_bytes());
        let d = Superblock::decode(&b, 0, TOTAL);
        if ok {
            assert!(d.unwrap().encrypted());
        } else {
            assert_eq!(d, Err(FormatError::UnknownFeatures));
        }
    }
    // Nœud d'objet : drapeau ENCRYPTED (octets 34..36), nonce d'objet
    // (octets 80..96) ; un drapeau sans nonce est refusé.
    let n = file_node(3, NodeContent::Inline(b"abc".to_vec()));
    let good = n.encode().unwrap();
    for (off, want) in [
        (34usize, FormatError::BadFlags),
        (35, FormatError::BadFlags),
        (80, FormatError::NonZeroReserved),
        (95, FormatError::NonZeroReserved),
    ] {
        let mut b = good;
        b[off] = 1;
        assert_eq!(ObjectNode::decode(&b), Err(want), "octet {off}");
    }
}

/// Mutations v2 de `radix.rs` : enfants de la carte d'espace (blocs de
/// bits au niveau 0, carte au-dessus) et entrée née avec son bloc.
#[test]
fn space_map_radix_children_and_equal_birth() {
    let leaf = Pointer {
        block: 9,
        birth: 3,
        checksum: 1,
        kind: BlockKind::Bitmap,
        level: 0,
    };
    // Niveau 0 : des blocs de bits ; une naissance égale à celle du bloc
    // est permise.
    let b = encode_radix(&[Some(leaf)], BlockKind::SpaceMap, 0, 0, 3).unwrap();
    let p0 = Pointer {
        block: 10,
        birth: 3,
        checksum: crc32c(&b),
        kind: BlockKind::SpaceMap,
        level: 0,
    };
    assert_eq!(check_radix(&b, &p0, 0), Ok(()));
    let object = Pointer {
        kind: BlockKind::ObjectNode,
        ..leaf
    };
    assert_eq!(
        encode_radix(&[Some(object)], BlockKind::SpaceMap, 0, 0, 3),
        Err(FormatError::BadKind)
    );
    // Niveau 1 : des blocs de carte de niveau 0.
    let b1 = encode_radix(&[Some(p0)], BlockKind::SpaceMap, 1, 0, 3).unwrap();
    let p1 = Pointer {
        block: 11,
        level: 1,
        checksum: crc32c(&b1),
        ..p0
    };
    assert_eq!(check_radix(&b1, &p1, 0), Ok(()));
    assert_eq!(
        encode_radix(&[Some(leaf)], BlockKind::SpaceMap, 1, 0, 3),
        Err(FormatError::BadKind)
    );
    // Un genre qui n'est pas un radix n'a pas d'enfants.
    assert_eq!(
        encode_radix(&[Some(leaf)], BlockKind::DirTree, 0, 0, 3),
        Err(FormatError::BadKind)
    );
}

/// Réservation du chiffrement des noms (5.13) : la longueur d'un nom tient
/// sur 16 bits pour qu'un nom chiffré et rempli (jusqu'à 312 octets) entre
/// dans une entrée. Depuis 0.21.0, un nom stocké de plus de 255 octets
/// n'est accepté que de la forme d'un nom chiffré (88 à 312 octets, au pas
/// de 32), et un dossier marqué chiffré porte son nonce.
#[test]
fn encrypted_name_reservations_take_only_their_shape() {
    // Longueur sur 16 bits, petit-boutiste, dans les feuilles et les
    // nœuds internes.
    let leaf = DirNode::Leaf(vec![entry("ab", 16)]);
    let b = leaf.encode(2, 3, 0).unwrap();
    assert_eq!(&b[41..43], &2u16.to_le_bytes());
    let child = Pointer {
        block: 9,
        birth: 3,
        checksum: 1,
        kind: BlockKind::DirTree,
        level: 0,
    };
    let inner = DirNode::Inner(vec![(b"a".to_vec(), child), (b"b".to_vec(), child)]);
    let bi = inner.encode(2, 3, 1).unwrap();
    assert_eq!(&bi[32..34], &1u16.to_le_bytes());
    assert_eq!(bi[34], b'a');
    assert_eq!(&bi[35..37], &9u64.to_le_bytes()[..2]);
    assert_eq!(DirNode::decode(&bi).unwrap().1, inner);
    // 256 et 313 octets : ni un nom clair ni la forme d'un nom chiffré,
    // refusés à l'écriture comme à la lecture.
    for len in [256usize, 313] {
        let long = DirNode::Leaf(vec![DirEntry {
            name: vec![b'a'; len],
            object: 16,
            kind: ObjectKind::File,
        }]);
        assert_eq!(long.encode(2, 3, 0), Err(FormatError::BadName), "{len}");
        let mut raw = [0u8; BLOCK_SIZE];
        raw[..32].copy_from_slice(&b[..32]);
        raw[32..40].copy_from_slice(&16u64.to_le_bytes());
        raw[40] = 1;
        raw[41..43].copy_from_slice(&u16::try_from(len).unwrap().to_le_bytes());
        raw[43..43 + len].fill(b'a');
        assert_eq!(DirNode::decode(&raw), Err(FormatError::BadName), "{len}");
    }
    // Une longueur qui sort du bloc : refusée sans allocation.
    let mut raw = b;
    raw[41..43].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(DirNode::decode(&raw).is_err());
    // Dossier marqué chiffré (drapeau 0 du nœud, noms chiffrés) sans
    // nonce : refusé.
    let mut d = file_node(0, NodeContent::Directory(None));
    d.kind = ObjectKind::Directory;
    let mut nb = d.encode().unwrap();
    nb[34] = 1;
    assert_eq!(ObjectNode::decode(&nb), Err(FormatError::BadFlags));
}
