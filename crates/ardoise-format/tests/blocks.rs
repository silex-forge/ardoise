//! Blocs du format v1 : superbloc, en-tête, nœud d'objet, radix, carte,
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
        mirror: false,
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
    assert_eq!(&b[8..10], &1u16.to_le_bytes());
    assert_eq!(b[10], 1);
    assert_eq!(b[11], 0);
    assert_eq!(b[12], 0);
    assert_eq!(b[13], 1);
    assert_eq!(&b[16..20], &4096u32.to_le_bytes());
    assert_eq!(&b[24..32], &TOTAL.to_le_bytes());
    assert_eq!(&b[32..40], &4u64.to_le_bytes());
    assert_eq!(&b[120..128], &16u64.to_le_bytes());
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
    assert_eq!(
        dec(&set(8, &2u16.to_le_bytes())),
        Err(FormatError::BadVersion)
    );
    assert_eq!(dec(&set(10, &[2])), Err(FormatError::BadChecksumAlgorithm));
    assert_eq!(dec(&set(13, &[2])), Err(FormatError::BadMetadataCopies));
    assert_eq!(dec(&set(14, &[1])), Err(FormatError::NonZeroReserved));
    assert_eq!(
        dec(&set(16, &512u32.to_le_bytes())),
        Err(FormatError::BadBlockSize)
    );
    assert_eq!(
        dec(&set(20, &1u32.to_le_bytes())),
        Err(FormatError::UnknownFeatures)
    );
    assert_eq!(
        dec(&set(24, &999u64.to_le_bytes())),
        Err(FormatError::BadVolumeSize)
    );
    assert_eq!(
        dec(&set(32, &0u64.to_le_bytes())),
        Err(FormatError::BadGeneration)
    );
    assert_eq!(
        dec(&set(120, &15u64.to_le_bytes())),
        Err(FormatError::BadNextObject)
    );
    // Radix de hauteur 1 : 128 identifiants.
    assert!(dec(&set(120, &128u64.to_le_bytes())).is_ok());
    assert_eq!(
        dec(&set(120, &129u64.to_le_bytes())),
        Err(FormatError::BadNextObject)
    );
    assert!(dec(&set(136, &500u64.to_le_bytes())).is_ok());
    assert_eq!(
        dec(&set(136, &501u64.to_le_bytes())),
        Err(FormatError::BadReservedBlocks)
    );
    assert!(dec(&set(144, &1000u64.to_le_bytes())).is_ok());
    assert_eq!(
        dec(&set(144, &1001u64.to_le_bytes())),
        Err(FormatError::BadUsedBlocks)
    );
    assert_eq!(dec(&set(152, &[1])), Err(FormatError::NonZeroReserved));
    assert_eq!(dec(&set(4087, &[1])), Err(FormatError::NonZeroReserved));
    // Pointeurs racines : nul, genre, naissance future, hors volume.
    assert_eq!(dec(&set(56, &[0; 32])), Err(FormatError::MissingPointer));
    assert_eq!(dec(&set(88, &[0; 32])), Err(FormatError::MissingPointer));
    assert_eq!(dec(&set(80, &[6])), Err(FormatError::BadKind));
    assert_eq!(
        dec(&set(64, &5u64.to_le_bytes())),
        Err(FormatError::BadBirth)
    );
    assert_eq!(
        dec(&set(56, &999u64.to_le_bytes())),
        Err(FormatError::PointerOutOfVolume)
    );
    assert_eq!(dec(&set(81, &[6])), Err(FormatError::BadLevel));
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
    // Hauteur 1 : 128 × 32 768 blocs.
    let mut s = sb();
    s.total_blocks = 128 * 32768;
    assert!(s.encode().is_ok());
    s.total_blocks = 128 * 32768 + 1;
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
    assert_eq!(ObjectNode::decode(&t.encode().unwrap()), Ok(t));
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
    // Table des domaines : multiple de 32, au moins 32.
    let mut t = base.clone();
    t.id = OBJ_DOMAINS;
    t.kind = ObjectKind::DomainTable;
    t.parent = 0;
    t.size = 32;
    t.content = NodeContent::Inline(vec![0; 32]);
    assert!(t.encode().is_ok());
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

#[test]
fn radix_block_round_trip_and_digits() {
    let mut entries = vec![None; 128];
    entries[0] = Some(p(5, BlockKind::ObjectNode, 0));
    entries[127] = Some(p(6, BlockKind::ObjectNode, 0));
    let b = encode_radix(&entries).unwrap();
    for (i, want) in entries.iter().enumerate() {
        assert_eq!(radix_entry(&b, i as u64), Ok(*want));
    }
    assert_eq!(radix_entry(&b, 128), Err(FormatError::Truncated));
    assert_eq!(
        encode_radix(&vec![None; 129]),
        Err(FormatError::NodeOverflow)
    );
    assert_eq!(radix_digit(0b1010101_0000011, 0), 0b0000011);
    assert_eq!(radix_digit(0b1010101_0000011, 1), 0b1010101);
    assert_eq!(radix_digit(u64::MAX, 6), 127);
    assert_eq!(radix_capacity(1), 128);
    assert_eq!(radix_capacity(6), 1 << 42);
    assert_eq!(radix_height_for(1), 1);
    assert_eq!(radix_height_for(128), 1);
    assert_eq!(radix_height_for(129), 2);
    assert_eq!(radix_height_for(1 << 42), 6);
}

#[test]
fn bitmap_bits() {
    let mut b = [0u8; BLOCK_SIZE];
    bitmap_set(&mut b, 0, true);
    bitmap_set(&mut b, 9, true);
    bitmap_set(&mut b, 32767, true);
    assert_eq!(b[0], 1);
    assert_eq!(b[1], 2);
    assert_eq!(b[4095], 0x80);
    assert!(bitmap_get(&b, 9));
    assert!(!bitmap_get(&b, 10));
    assert!(!bitmap_get(&b, 32768));
    assert_eq!(bitmap_count(&b), 3);
    bitmap_set(&mut b, 9, false);
    assert_eq!(bitmap_count(&b), 2);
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
    assert_eq!(b[41], 1);
    assert_eq!(b[42], b'a');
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
}
