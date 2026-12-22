//! Le format du chiffrement au repos (0.19.0) : étendue scellée de 72
//! octets, feuilles scellées, nœud chiffré, domaine chiffré, table des
//! clés. Valeurs d'essai publiques, aucune clé réelle.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use ardoise_format::*;

fn sealed(logical: u32, length: u16, physical: u64, n: u8) -> Extent {
    Extent {
        logical,
        length,
        physical,
        birth: 3,
        checksum: 0x0102_0304,
        seal: Some(Seal {
            nonce: [n; SEAL_NONCE_LEN],
            tag: [n ^ 0xFF; SEAL_TAG_LEN],
        }),
    }
}

fn node(content: NodeContent, size: u64) -> ObjectNode {
    ObjectNode {
        id: 20,
        generation: 3,
        kind: ObjectKind::File,
        domain: 1,
        size,
        created: 5,
        modified: 6,
        parent: 2,
        blocks: 1,
        dated: false,
        object_nonce: Some([0x5A; OBJECT_NONCE_LEN]),
        content,
    }
}

#[test]
fn sealed_extent_is_72_bytes_and_round_trips() {
    let e = sealed(7, 16, 40, 1);
    assert_eq!(e.size(), SEALED_EXTENT_SIZE);
    assert_eq!(SEALED_EXTENT_SIZE, 72);
    // Sur 32 octets, une étendue scellée ne s'écrit pas, et un drapeau
    // ne se lit pas.
    assert_eq!(e.encode(), Err(FormatError::BadFlags));
    let mut clear = e;
    clear.seal = None;
    let mut b = clear.encode().unwrap();
    b[6] = 1;
    assert_eq!(Extent::decode(&b), Err(FormatError::BadExtent));
    // Dans un nœud : relue à l'identique.
    let e = Extent { logical: 0, ..e };
    let n = node(NodeContent::Extents(vec![e]), 16 * BLOCK_SIZE as u64);
    let n = ObjectNode { blocks: 17, ..n };
    let block = n.encode().unwrap();
    assert_eq!(ObjectNode::decode(&block).unwrap(), n);
}

#[test]
fn a_node_does_not_mix_sealed_and_clear_extents() {
    let mut clear = sealed(16, 16, 80, 2);
    clear.seal = None;
    let mixed = vec![sealed(0, 16, 40, 1), clear];
    let n = ObjectNode {
        blocks: 33,
        ..node(NodeContent::Extents(mixed), 32 * BLOCK_SIZE as u64)
    };
    assert_eq!(n.encode(), Err(FormatError::BadFlags));
    // Chiffré sans étendues scellées, ou l'inverse : refusé aussi.
    let only_clear = ObjectNode {
        blocks: 17,
        ..node(NodeContent::Extents(vec![clear]), 16 * BLOCK_SIZE as u64)
    };
    assert_eq!(only_clear.encode(), Err(FormatError::BadFlags));
    let plain = ObjectNode {
        object_nonce: None,
        domain: 0,
        blocks: 17,
        ..node(
            NodeContent::Extents(vec![sealed(0, 16, 40, 1)]),
            16 * BLOCK_SIZE as u64,
        )
    };
    assert_eq!(plain.encode(), Err(FormatError::BadFlags));
}

#[test]
fn sealed_limits_inline_and_per_node() {
    assert_eq!(max_inline(false), MAX_INLINE);
    assert_eq!(max_inline(true), 3032);
    assert_eq!(max_node_extents(true), 42);
    // Données en ligne scellées : taille + 40 octets rangés.
    let size = 3032u64;
    let ok = node(NodeContent::Inline(vec![1; 3032 + SEAL_LEN]), size);
    assert_eq!(ObjectNode::decode(&ok.encode().unwrap()).unwrap(), ok);
    let short = node(NodeContent::Inline(vec![1; 3032]), size);
    assert_eq!(short.encode(), Err(FormatError::BadSize));
    let over = node(NodeContent::Inline(vec![1; 3033 + SEAL_LEN]), 3033);
    assert!(over.encode().is_err());
    // 42 étendues scellées tiennent dans le nœud, 43 non.
    let list = |n: u32| -> Vec<Extent> {
        (0..n)
            .map(|i| sealed(i, 1, 100 + u64::from(i), i as u8))
            .collect()
    };
    let fits = ObjectNode {
        blocks: 43,
        ..node(NodeContent::Extents(list(42)), 42 * BLOCK_SIZE as u64)
    };
    assert!(fits.encode().is_ok());
    let too_many = ObjectNode {
        blocks: 44,
        ..node(NodeContent::Extents(list(43)), 43 * BLOCK_SIZE as u64)
    };
    assert_eq!(too_many.encode(), Err(FormatError::BadEntryCount));
}

#[test]
fn sealed_leaves_hold_56_extents() {
    assert_eq!(EXTENT_LEAF_MAX_SEALED, 56);
    let list = |n: u32| -> Vec<Extent> {
        (0..n)
            .map(|i| sealed(i, 1, 100 + u64::from(i), i as u8))
            .collect()
    };
    let leaf = ExtentNode::Leaf(list(56));
    let b = leaf.encode(20, 3, 0).unwrap();
    assert_eq!(ExtentNode::decode(&b).unwrap().1, leaf);
    assert!(ExtentNode::Leaf(list(57)).encode(20, 3, 0).is_err());
    let mut mixed = list(3);
    mixed[1].seal = None;
    assert_eq!(
        ExtentNode::Leaf(mixed).encode(20, 3, 0),
        Err(FormatError::BadFlags)
    );
}

#[test]
fn an_encrypted_node_needs_a_nonce_and_a_file() {
    let n = node(NodeContent::Inline(vec![0; SEAL_LEN]), 0);
    let zero = ObjectNode {
        object_nonce: Some([0; OBJECT_NONCE_LEN]),
        ..n.clone()
    };
    assert_eq!(zero.encode(), Err(FormatError::BadFlags));
    // Un dossier aux noms chiffrés (0.21.0) porte un nonce non nul.
    let dir = ObjectNode {
        kind: ObjectKind::Directory,
        content: NodeContent::Directory(None),
        ..n.clone()
    };
    let b = dir.encode().unwrap();
    assert_eq!(ObjectNode::decode(&b).unwrap(), dir);
    let zero_dir = ObjectNode {
        object_nonce: Some([0; OBJECT_NONCE_LEN]),
        ..dir
    };
    assert_eq!(zero_dir.encode(), Err(FormatError::BadFlags));
    // Ni la table des domaines ni celle des clés ne se chiffrent.
    let table = ObjectNode {
        id: 1,
        kind: ObjectKind::DomainTable,
        parent: 0,
        domain: 0,
        size: 128,
        content: NodeContent::Inline(vec![0; 128 + SEAL_LEN]),
        ..n
    };
    assert_eq!(table.encode(), Err(FormatError::BadFlags));
}

/// Nom chiffré (0.21.0) : hachage (16) ‖ nonce (24) ‖ nom rempli à 32
/// octets près ‖ étiquette (16), soit 88 à 312 octets.
#[test]
fn sealed_names_are_88_to_312_bytes_in_steps_of_32() {
    assert_eq!(sealed_name_len(1), 88);
    assert_eq!(sealed_name_len(32), 88);
    assert_eq!(sealed_name_len(33), 120);
    assert_eq!(sealed_name_len(255), 312);
    assert_eq!(MAX_SEALED_NAME_LEN, 312);
    for len in 1..=MAX_NAME_LEN {
        let stored = vec![0xA5; sealed_name_len(len)];
        assert_eq!(validate_sealed_name(&stored), Ok(()), "{len}");
        assert_eq!(validate_stored_name(&stored, true), Ok(()));
    }
    for len in [0usize, 56, 87, 89, 100, 119, 313, 344] {
        assert_eq!(
            validate_sealed_name(&vec![0xA5; len]),
            Err(FormatError::BadName),
            "{len}"
        );
    }
    // Un dossier en clair n'accepte que des noms clairs ; un dossier aux
    // noms chiffrés, que des noms chiffrés.
    assert_eq!(validate_stored_name(b"a", true), Err(FormatError::BadName));
    assert_eq!(
        validate_stored_name(&[0xA5; 88], false),
        Err(FormatError::BadName)
    );
    // Un nœud de dossier, qui ne connaît pas son dossier, accepte l'un et
    // l'autre, triés octet par octet.
    let leaf = DirNode::Leaf(vec![
        DirEntry {
            name: vec![0x10; 88],
            object: 16,
            kind: ObjectKind::File,
        },
        DirEntry {
            name: vec![0xF0; 312],
            object: 17,
            kind: ObjectKind::Directory,
        },
    ]);
    let b = leaf.encode(20, 3, 0).unwrap();
    assert_eq!(DirNode::decode(&b).unwrap().1, leaf);
}

#[test]
fn encrypted_domain_records_round_trip_and_system_stays_clear() {
    let d = Domain {
        limit: 100,
        usage: 4,
        user: 1,
        application: 2,
        kind: DomainKind::Config,
        objects_limit: 10,
        objects: 3,
        cipher: CIPHER_XCHACHA20_POLY1305,
        key_version: 7,
    };
    assert!(d.encrypted());
    let b = d.encode();
    assert_eq!(b[33], 1);
    assert_eq!(&b[36..40], &7u32.to_le_bytes());
    assert_eq!(Domain::decode(&b), Ok(d));
    // Sans chiffrement, pas de version ; algorithme inconnu refusé.
    let mut bad = b;
    bad[33] = 0;
    assert!(Domain::decode(&bad).is_err());
    let mut bad = b;
    bad[33] = 2;
    assert!(Domain::decode(&bad).is_err());
    // Le domaine système ne se chiffre jamais.
    let system = Domain {
        kind: DomainKind::System,
        limit: u64::MAX,
        user: 0,
        application: 0,
        objects_limit: 0,
        objects: 0,
        ..d
    };
    assert!(check_domain(0, &system).is_err());
}

fn slot(kind: SlotKind, version: u32, n: u8) -> KeySlot {
    KeySlot {
        kind,
        version,
        salt: [n; SLOT_SALT_LEN],
        nonce: [n.wrapping_add(1); SEAL_NONCE_LEN],
        wrapped: [n.wrapping_add(2); WRAPPED_KEY_LEN],
    }
}

const PHRASE: SlotKind = SlotKind::Passphrase {
    m_kib: 65536,
    t: 3,
    p: 1,
};

#[test]
fn key_table_layout_and_round_trip() {
    let mut t = KeyTable::default();
    assert_eq!(t.version(), None);
    t.slots[0] = Some(slot(PHRASE, 2, 1));
    t.slots[1] = Some(slot(SlotKind::Recovery, 2, 9));
    let b = t.encode().unwrap();
    assert_eq!(b.len(), KEY_TABLE_SIZE);
    assert_eq!(KEY_TABLE_SIZE, 8 * 128);
    assert_eq!(b[0], 1);
    assert_eq!(&b[4..8], &2u32.to_le_bytes());
    assert_eq!(&b[8..12], &65536u32.to_le_bytes());
    assert_eq!(&b[12..16], &3u32.to_le_bytes());
    assert_eq!(&b[16..20], &1u32.to_le_bytes());
    assert_eq!(&b[24..40], &[1; 16]);
    assert_eq!(&b[40..64], &[2; 24]);
    assert_eq!(&b[64..112], &[3; 48]);
    assert_eq!(b[128], 2);
    assert!(b[256..].iter().all(|&x| x == 0));
    assert_eq!(KeyTable::decode(&b), Ok(t));
    assert_eq!(t.version(), Some(2));
    assert_eq!(t.slots[0].unwrap().bound_bytes(), b[..64]);
}

#[test]
fn key_table_refuses_every_rule() {
    let mut t = KeyTable::default();
    t.slots[0] = Some(slot(PHRASE, 1, 1));
    let good = t.encode().unwrap();
    let refused = |b: &[u8]| KeyTable::decode(b) == Err(FormatError::BadKeyTable);
    // Taille : exactement 8 emplacements (un 9ᵉ n'a pas de place).
    assert!(refused(&good[..1023]));
    let mut nine = good.to_vec();
    nine.extend_from_slice(&[0; 128]);
    assert!(refused(&nine));
    // Octets réservés, genre inconnu, paramètres incohérents avec le genre.
    for at in [1usize, 3, 20, 23, 112, 127] {
        let mut b = good;
        b[at] = 1;
        assert!(refused(&b), "octet {at}");
    }
    for kind in [0u8, 3, 255] {
        let mut b = good;
        b[0] = kind;
        assert!(refused(&b), "genre {kind}");
    }
    let mut b = good;
    b[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert!(refused(&b));
    let mut r = KeyTable::default();
    r.slots[0] = Some(slot(SlotKind::Recovery, 1, 1));
    let mut b = r.encode().unwrap();
    b[8] = 1;
    assert!(refused(&b));
    // Emplacement vide qui n'est pas nul.
    let mut b = good;
    b[200] = 1;
    assert!(refused(&b));
    // Deux versions de clé maîtresse.
    t.slots[1] = Some(slot(SlotKind::Recovery, 2, 5));
    assert_eq!(t.encode(), Err(FormatError::BadKeyTable));
}

#[test]
fn the_key_table_is_object_4_in_the_system_domain() {
    assert_eq!(OBJ_KEYS, 4);
    let t = KeyTable::default().encode().unwrap();
    let n = ObjectNode {
        id: OBJ_KEYS,
        kind: ObjectKind::KeyTable,
        domain: 0,
        parent: 0,
        object_nonce: None,
        size: KEY_TABLE_SIZE as u64,
        ..node(NodeContent::Inline(t.to_vec()), 0)
    };
    assert_eq!(ObjectNode::decode(&n.encode().unwrap()).unwrap(), n);
    let short = ObjectNode {
        size: 512,
        content: NodeContent::Inline(vec![0; 512]),
        ..n.clone()
    };
    assert_eq!(short.encode(), Err(FormatError::BadSize));
}
