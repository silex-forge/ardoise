//! Tests écrits pour tuer les mutations que la campagne de `cargo mutants`
//! du jalon A.1 avait laissées survivre (chaque test cite la mutation).
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use ardoise_format::*;

fn file_node() -> ObjectNode {
    ObjectNode {
        dated: false,
        object_nonce: None,
        id: 20,
        generation: 3,
        kind: ObjectKind::File,
        domain: 0,
        size: 0,
        created: 5,
        modified: 6,
        parent: 2,
        blocks: 1,
        content: NodeContent::Inline(vec![]),
    }
}

/// node.rs : `&&` changé en `||` dans la règle de la table des domaines.
#[test]
fn the_domain_table_belongs_to_domain_zero() {
    let mut t = file_node();
    t.id = OBJ_DOMAINS;
    t.kind = ObjectKind::DomainTable;
    t.parent = 0;
    t.size = 128;
    t.content = NodeContent::Inline(vec![0; 128]);
    assert!(t.encode().is_ok());
    t.domain = 1;
    assert_eq!(t.encode(), Err(FormatError::BadObjectKind));
}

/// node.rs : `parent < OBJECT_ID_LIMIT` changé en `==`.
#[test]
fn an_ordinary_parent_is_accepted_up_to_the_limit() {
    for parent in [FIRST_USER_OBJECT, 21, OBJECT_ID_LIMIT - 1] {
        let mut n = file_node();
        n.parent = parent;
        assert!(n.encode().is_ok(), "parent {parent}");
    }
    let mut n = file_node();
    n.parent = OBJECT_ID_LIMIT;
    assert_eq!(n.encode(), Err(FormatError::BadParent));
}

/// kinds.rs : bras de `DomainKind::from_byte` supprimés.
#[test]
fn every_domain_kind_decodes() {
    let all = [
        DomainKind::System,
        DomainKind::Config,
        DomainKind::Cache,
        DomainKind::Data,
        DomainKind::User,
    ];
    for (b, k) in (0u8..).zip(all) {
        assert_eq!(DomainKind::from_byte(b), Ok(k));
    }
    assert_eq!(DomainKind::from_byte(5), Err(FormatError::BadDomainKind));
}

/// radix.rs : `>= 8` changé en `< 8` dans `bitmap_set_range`.
#[test]
fn bitmap_set_range_sets_exactly_the_range() {
    for (start, end) in [
        (0u64, 3u64),
        (0, 8),
        (0, 9),
        (5, 21),
        (8, 16),
        (32500, 40000),
    ] {
        let mut b = [0u8; BLOCK_SIZE];
        bitmap_set_range(&mut b, start, end);
        assert_eq!(bitmap_count(&b), end.min(BITMAP_BITS) - start);
        for bit in start.saturating_sub(16)..(end + 16).min(BITMAP_BITS) {
            assert_eq!(
                bitmap_get(&b, bit),
                bit >= start && bit < end,
                "[{start}, {end}) bit {bit}"
            );
        }
    }
}

fn ptr(block: u64, kind: BlockKind, level: u8) -> Pointer {
    Pointer {
        block,
        birth: 1,
        checksum: 7,
        kind,
        level,
    }
}

fn ext(logical: u32) -> Extent {
    Extent {
        seal: None,
        logical,
        length: 1,
        physical: 100 + u64::from(logical),
        birth: 3,
        checksum: 1,
    }
}

/// Bloc d'arbre dont l'en-tête annonce `count` entrées (contenu à zéro).
fn announced(kind: BlockKind, level: u8, count: u32) -> Block {
    let mut b = [0u8; BLOCK_SIZE];
    NodeHeader {
        kind,
        level,
        count,
        object: 40,
        generation: 3,
    }
    .write(&mut b)
    .unwrap();
    b
}

/// btree.rs : `n > EXTENT_LEAF_MAX` et `n > EXTENT_INNER_MAX` changés en
/// `<`, `>=` ou `==` dans `ExtentNode::decode`.
#[test]
fn extent_node_counts_are_decoded_up_to_their_bound() {
    for n in [1u32, 2, 126, 127] {
        let leaf = ExtentNode::Leaf((0..n).map(ext).collect());
        let b = leaf.encode(40, 3, 0).unwrap();
        assert_eq!(ExtentNode::decode(&b).unwrap().1, leaf, "feuille de {n}");
    }
    for n in [2u32, 3, 100, 101] {
        let inner = ExtentNode::Inner(
            (0..n)
                .map(|i| (i, ptr(10, BlockKind::ExtentTree, 0)))
                .collect(),
        );
        let b = inner.encode(40, 3, 1).unwrap();
        assert_eq!(ExtentNode::decode(&b).unwrap().1, inner, "interne de {n}");
    }
    for (level, n) in [(0u8, 128u32), (1, 102), (0, u32::MAX), (1, u32::MAX)] {
        let b = announced(BlockKind::ExtentTree, level, n);
        assert_eq!(
            ExtentNode::decode(&b).map(|_| ()),
            Err(FormatError::BadEntryCount),
            "niveau {level}, {n} annoncées"
        );
    }
}

/// btree.rs : borne du nombre d'entrées de `DirNode::decode` changée en `==`
/// ou en `>=` (relecture n° 1, m9 : à la borne exacte, l'erreur rendue est
/// celle du contenu, pas celle du compte).
#[test]
fn dir_node_count_beyond_the_space_is_refused_first() {
    let max = u32::try_from(NODE_SPACE / 12).unwrap();
    for (level, want) in [
        (0u8, FormatError::BadObjectKind),
        (1, FormatError::MissingPointer),
    ] {
        let b = announced(BlockKind::DirTree, level, max);
        assert_eq!(
            DirNode::decode(&b).map(|_| ()),
            Err(want),
            "{max} annoncées, niveau {level}"
        );
    }
    for n in [max + 1, max + 2, u32::MAX] {
        for level in [0u8, 1] {
            let b = announced(BlockKind::DirTree, level, n);
            assert_eq!(
                DirNode::decode(&b).map(|_| ()),
                Err(FormatError::BadEntryCount),
                "{n} annoncées"
            );
        }
    }
}

/// radix.rs : `<` changé en `<=` dans `radix_height_for`.
#[test]
fn radix_height_is_the_smallest_that_fits() {
    for (n, h) in [
        (0u64, 1u8),
        (1, 1),
        (127, 1),
        (128, 2),
        (127 * 127, 2),
        (127 * 127 + 1, 3),
        (OBJECT_ID_LIMIT, 7),
    ] {
        assert_eq!(radix_height_for(n), h, "{n} indices");
    }
}

/// superblock.rs : `next_object > OBJECT_ID_LIMIT` changé en `>=`.
#[test]
fn next_object_may_reach_the_identifier_limit() {
    let s = Superblock {
        incompat: 0,
        mirror: false,
        ro_compat: 0,
        compat: 0,
        total_blocks: 1000,
        generation: 4,
        uuid: [9; 16],
        object_table: ptr(10, BlockKind::ObjectTable, 6),
        space_map: ptr(11, BlockKind::SpaceMap, 0),
        next_object: OBJECT_ID_LIMIT,
        commit_time: 123,
        reserved_blocks: 20,
        used_blocks: 20,
    };
    let b = s.encode().unwrap();
    assert_eq!(
        Superblock::decode(&b, 0, 1000).map(|d| d.next_object),
        Ok(OBJECT_ID_LIMIT)
    );
    let mut over = s;
    over.next_object = OBJECT_ID_LIMIT + 1;
    assert_eq!(over.encode().map(|_| ()), Err(FormatError::BadNextObject));
}

/// superblock.rs : `positions` remplacé par une constante.
#[test]
fn superblock_positions() {
    assert_eq!(positions(64), [0, 1, 62, 63]);
    assert_eq!(positions(1000), [0, 1, 998, 999]);
}

/// codec.rs : `end > len` changé en `>=` dans `Writer::skip`.
#[test]
fn writer_may_skip_to_the_very_end() {
    let mut buf = [0u8; 4];
    let mut w = codec::Writer::new(&mut buf);
    assert_eq!(w.skip(4), Ok(()));
    assert_eq!(w.skip(1), Err(FormatError::NodeOverflow));
    let mut buf = [0u8; 4];
    assert_eq!(
        codec::Writer::new(&mut buf).skip(5),
        Err(FormatError::NodeOverflow)
    );
}

/// btree.rs : `used > NODE_SPACE` changé en `>=` (nœud rempli à l'octet).
#[test]
fn a_dir_leaf_may_fill_its_block_exactly() {
    // 16 entrées de 11 + 243 octets = 4 064 = NODE_SPACE.
    assert_eq!(16 * (11 + 243), NODE_SPACE);
    let leaf = DirNode::Leaf(
        (0..16u8)
            .map(|i| {
                let mut name = vec![b'a' + i];
                name.extend(std::iter::repeat_n(b'z', 242));
                DirEntry {
                    name,
                    object: 16 + u64::from(i),
                    kind: ObjectKind::File,
                }
            })
            .collect(),
    );
    let b = leaf.encode(40, 3, 0).unwrap();
    assert_eq!(DirNode::decode(&b).unwrap().1, leaf);
}

/// superblock.rs : `slot > 1 || …` changé en `&&` (case qui contredit la
/// parité de la génération).
#[test]
fn superblock_slot_must_match_generation_parity() {
    let s = Superblock {
        incompat: 0,
        mirror: false,
        ro_compat: 0,
        compat: 0,
        total_blocks: 1000,
        generation: 4,
        uuid: [9; 16],
        object_table: ptr(10, BlockKind::ObjectTable, 0),
        space_map: ptr(11, BlockKind::SpaceMap, 0),
        next_object: 16,
        commit_time: 123,
        reserved_blocks: 20,
        used_blocks: 20,
    };
    let mut b = s.encode().unwrap();
    b[40..48].copy_from_slice(&5u64.to_le_bytes());
    let sum = crc32c::crc32c(&b[..4088]);
    b[4088..].copy_from_slice(&u64::from(sum).to_le_bytes());
    assert_eq!(Superblock::decode(&b, 0, 1000), Err(FormatError::BadSlot));
}

/// node.rs : `modified < created` changé en `<=`.
#[test]
fn modification_may_equal_creation() {
    let mut n = file_node();
    n.modified = n.created;
    assert!(n.encode().is_ok());
}

/// node.rs : `h.count != 0 || …` changé en `&&` (données en ligne avec un
/// nombre d'entrées).
#[test]
fn inline_node_announces_no_entries() {
    let mut n = file_node();
    n.size = 3;
    n.content = NodeContent::Inline(b"abc".to_vec());
    let mut b = n.encode().unwrap();
    b[4] = 1;
    assert_eq!(ObjectNode::decode(&b), Err(FormatError::BadSize));
}

/// btree.rs : tailles d'entrée de dossier remplacées par des constantes.
#[test]
fn dir_entry_sizes() {
    assert_eq!(dir_leaf_entry_size(1), 12);
    assert_eq!(dir_leaf_entry_size(255), 266);
    assert_eq!(dir_inner_entry_size(1), 35);
    assert_eq!(dir_inner_entry_size(255), 289);
    // Un nœud interne de 16 noms de 244 octets déborde (16 × 277 > 4 064).
    let inner = DirNode::Inner(
        (0..16u8)
            .map(|i| {
                let mut name = vec![b'a' + i];
                name.extend(std::iter::repeat_n(b'z', 242));
                (name, ptr(10, BlockKind::DirTree, 0))
            })
            .collect(),
    );
    assert_eq!(
        inner.encode(40, 3, 1).map(|_| ()),
        Err(FormatError::NodeOverflow)
    );
}

/// node.rs : `end > limit` changé en `>=` dans `check_extent_order`.
#[test]
fn extents_may_end_exactly_at_the_limit() {
    assert_eq!(check_extent_order(&[ext(0)], 1), Ok(()));
    assert_eq!(check_extent_order(&[ext(0), ext(1)], 2), Ok(()));
    assert_eq!(
        check_extent_order(&[ext(0), ext(1)], 1),
        Err(FormatError::ExtentBeyondSize)
    );
}

/// node.rs : `blocks_for(size) > MAX_FILE_BLOCKS` changé en `>=`.
#[test]
fn the_largest_file_size_is_accepted() {
    let mut n = file_node();
    n.size = MAX_FILE_BLOCKS * BLOCK_SIZE_U64;
    n.content = NodeContent::Extents(vec![]);
    assert!(n.encode().is_ok());
}

/// kinds.rs : bras de `ObjectKind::from_byte` supprimés.
#[test]
fn every_object_kind_decodes() {
    assert_eq!(ObjectKind::from_byte(1), Ok(ObjectKind::File));
    assert_eq!(ObjectKind::from_byte(2), Ok(ObjectKind::Directory));
    assert_eq!(ObjectKind::from_byte(3), Ok(ObjectKind::DomainTable));
    assert_eq!(ObjectKind::from_byte(4), Ok(ObjectKind::KeyTable));
    for b in [0u8, 5, 255] {
        assert_eq!(ObjectKind::from_byte(b), Err(FormatError::BadObjectKind));
    }
}

/// superblock.rs : `total_blocks > MAX_VOLUME_BLOCKS` changé en `>=`.
#[test]
fn the_largest_volume_is_accepted() {
    let s = Superblock {
        incompat: 0,
        mirror: false,
        ro_compat: 0,
        compat: 0,
        total_blocks: MAX_VOLUME_BLOCKS,
        generation: 4,
        uuid: [9; 16],
        object_table: ptr(10, BlockKind::ObjectTable, 0),
        space_map: ptr(11, BlockKind::SpaceMap, 3),
        next_object: 16,
        commit_time: 123,
        reserved_blocks: 20,
        used_blocks: 20,
    };
    assert_eq!(s.validate(), Ok(()));
    let mut over = s;
    over.total_blocks = MAX_VOLUME_BLOCKS + 1;
    assert_eq!(over.validate(), Err(FormatError::BadVolumeSize));
}

/// radix.rs : `|=` changé en `^=` dans `bitmap_set`.
#[test]
fn setting_a_bit_twice_keeps_it_set() {
    let mut b = [0u8; BLOCK_SIZE];
    for _ in 0..2 {
        bitmap_set(&mut b, 100, true);
        assert!(bitmap_get(&b, 100));
    }
    bitmap_set(&mut b, 100, false);
    bitmap_set(&mut b, 100, false);
    assert!(!bitmap_get(&b, 100));
}

/// superblock.rs : garde de position remplacée par `true` (copie lue
/// ailleurs qu'aux quatre positions).
#[test]
fn a_superblock_read_elsewhere_is_refused() {
    let s = Superblock {
        incompat: 0,
        mirror: true,
        ro_compat: 0,
        compat: 0,
        total_blocks: 1000,
        generation: 5,
        uuid: [9; 16],
        object_table: ptr(10, BlockKind::ObjectTable, 0),
        space_map: ptr(11, BlockKind::SpaceMap, 0),
        next_object: 16,
        commit_time: 123,
        reserved_blocks: 20,
        used_blocks: 20,
    };
    let b = s.encode().unwrap();
    assert!(Superblock::decode(&b, 999, 1000).is_ok());
    for pos in [2u64, 500, 997, 1000] {
        assert_eq!(
            Superblock::decode(&b, pos, 1000),
            Err(FormatError::BadSlot),
            "{pos}"
        );
    }
}

/// btree.rs : `check_level` remplacé par `Ok(())` (profondeur au-delà de 8).
#[test]
fn tree_nodes_beyond_the_depth_limit_are_refused() {
    for level in [MAX_TREE_DEPTH, 255] {
        let b = announced(BlockKind::ExtentTree, level, 1);
        assert_eq!(
            ExtentNode::decode(&b).map(|_| ()),
            Err(FormatError::BadLevel)
        );
        let b = announced(BlockKind::DirTree, level, 1);
        assert_eq!(DirNode::decode(&b).map(|_| ()), Err(FormatError::BadLevel));
    }
    let inner = ExtentNode::Inner(vec![(
        0,
        ptr(10, BlockKind::ExtentTree, MAX_TREE_DEPTH - 1),
    )]);
    assert_eq!(
        inner.encode(40, 3, MAX_TREE_DEPTH).map(|_| ()),
        Err(FormatError::BadLevel)
    );
}

/// domain.rs : bornes de `validate_domains` (relecture n° 1, I3) : de 1 à
/// 32 768 domaines.
#[test]
fn domain_table_holds_one_to_32768_domains() {
    let system = Domain {
        cipher: 0,
        key_version: 0,
        limit: u64::MAX,
        usage: 0,
        user: 0,
        application: 0,
        kind: DomainKind::System,
        objects_limit: 0,
        objects: 0,
    };
    let user = Domain {
        limit: 0,
        kind: DomainKind::User,
        ..system
    };
    let mut list = vec![system];
    list.resize(usize::try_from(MAX_DOMAINS).unwrap(), user);
    assert_eq!(validate_domains(&list), Ok(()));
    list.push(user);
    assert_eq!(validate_domains(&list), Err(FormatError::BadSize), "32769");
    assert_eq!(validate_domains(&[]), Err(FormatError::BadSize), "vide");
    assert_eq!(validate_domains(&[system]), Ok(()));
}
