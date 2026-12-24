//! Structures du format v2 : aller-retour, et refus de chaque règle de la
//! conception (section 5), à la borne et à la borne + 1.

use ardoise_format::*;

fn vol() -> Volume {
    Volume {
        total_blocks: 1000,
        generation: 10,
    }
}

fn ptr(block: u64, kind: BlockKind, level: u8) -> Pointer {
    Pointer {
        block,
        birth: 5,
        checksum: 0xDEAD_BEEF,
        kind,
        level,
    }
}

// ---------------------------------------------------------------- pointeur

#[test]
fn pointer_round_trip_and_layout() {
    let p = ptr(0x0102_0304_0506_0708, BlockKind::DirTree, 3);
    let b = Pointer::encode(Some(&p));
    assert_eq!(&b[0..8], &0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(&b[8..16], &5u64.to_le_bytes());
    assert_eq!(&b[16..20], &0xDEAD_BEEFu32.to_le_bytes());
    assert_eq!(&b[20..24], &[0, 0, 0, 0]);
    assert_eq!(b[24], 5);
    assert_eq!(b[25], 3);
    assert_eq!(Pointer::decode(&b), Ok(Some(p)));
}

#[test]
fn null_pointer_is_all_zero() {
    assert_eq!(Pointer::encode(None), [0u8; 32]);
    assert_eq!(Pointer::decode(&[0u8; 32]), Ok(None));
}

#[test]
fn pointer_with_block_zero_but_other_fields_is_refused() {
    let mut b = [0u8; 32];
    b[24] = 2;
    assert_eq!(Pointer::decode(&b), Err(FormatError::BadPointer));
}

#[test]
fn pointer_refuses_each_reserved_byte_and_high_checksum() {
    let base = Pointer::encode(Some(&ptr(9, BlockKind::ObjectNode, 0)));
    for i in (20..24).chain(26..32) {
        let mut b = base;
        b[i] = 1;
        assert!(Pointer::decode(&b).is_err(), "octet {i}");
    }
}

#[test]
fn pointer_refuses_unknown_kinds() {
    let base = Pointer::encode(Some(&ptr(9, BlockKind::ObjectNode, 0)));
    for k in [0u8, 1, 8, 9, 255] {
        let mut b = base;
        b[24] = k;
        assert_eq!(Pointer::decode(&b), Err(FormatError::BadKind), "genre {k}");
    }
    for k in 2u8..=7 {
        let mut b = base;
        b[24] = k;
        assert!(Pointer::decode(&b).is_ok(), "genre {k}");
    }
}

#[test]
fn pointer_check_bounds() {
    let v = vol();
    let ok = ptr(4, BlockKind::ObjectNode, 0);
    assert_eq!(ok.check(&v, BlockKind::ObjectNode, 0), Ok(()));
    // Superblocs et hors volume.
    for b in [0, 1, 998, 999, 1000, u64::MAX] {
        let p = ptr(b, BlockKind::ObjectNode, 0);
        assert!(p.check(&v, BlockKind::ObjectNode, 0).is_err(), "bloc {b}");
    }
    assert!(
        ptr(2, BlockKind::ObjectNode, 0)
            .check(&v, BlockKind::ObjectNode, 0)
            .is_ok()
    );
    assert!(
        ptr(997, BlockKind::ObjectNode, 0)
            .check(&v, BlockKind::ObjectNode, 0)
            .is_ok()
    );
    // Genre et niveau attendus.
    assert_eq!(
        ok.check(&v, BlockKind::DirTree, 0),
        Err(FormatError::BadKind)
    );
    assert_eq!(
        ok.check(&v, BlockKind::ObjectNode, 1),
        Err(FormatError::BadLevel)
    );
    // Naissance : 1 ≤ naissance ≤ génération montée.
    let mut p = ok;
    p.birth = 10;
    assert!(p.check(&v, BlockKind::ObjectNode, 0).is_ok());
    p.birth = 11;
    assert_eq!(
        p.check(&v, BlockKind::ObjectNode, 0),
        Err(FormatError::BadBirth)
    );
    p.birth = 0;
    assert_eq!(
        p.check(&v, BlockKind::ObjectNode, 0),
        Err(FormatError::BadBirth)
    );
}

// ---------------------------------------------------------------- étendue

fn ext(logical: u32, length: u16, physical: u64) -> Extent {
    Extent {
        seal: None,
        logical,
        length,
        physical,
        birth: 3,
        checksum: 0x1234_5678,
    }
}

#[test]
fn extent_round_trip_and_layout() {
    let e = ext(7, 16, 40);
    let b = e.encode().unwrap();
    assert_eq!(&b[0..4], &7u32.to_le_bytes());
    assert_eq!(&b[4..6], &16u16.to_le_bytes());
    assert_eq!(&b[6..8], &[0, 0]);
    assert_eq!(&b[8..16], &40u64.to_le_bytes());
    assert_eq!(&b[16..24], &3u64.to_le_bytes());
    assert_eq!(&b[24..28], &0x1234_5678u32.to_le_bytes());
    assert_eq!(Extent::decode(&b), Ok(e));
}

#[test]
fn extent_length_bounds_flags_and_high_sum() {
    for (len, ok) in [(0u16, false), (1, true), (16, true), (17, false)] {
        let b = ext(0, 1, 10).encode().unwrap();
        let mut b2 = b;
        b2[4..6].copy_from_slice(&len.to_le_bytes());
        assert_eq!(Extent::decode(&b2).is_ok(), ok, "longueur {len}");
    }
    let mut b = ext(0, 1, 10).encode().unwrap();
    b[6] = 1;
    assert_eq!(Extent::decode(&b), Err(FormatError::BadExtent));
    let mut b = ext(0, 1, 10).encode().unwrap();
    b[28] = 1;
    assert_eq!(Extent::decode(&b), Err(FormatError::BadChecksumHigh));
}

#[test]
fn extent_check_against_volume() {
    let v = vol();
    assert!(ext(0, 16, 2).check(&v).is_ok());
    assert!(ext(0, 16, 982).check(&v).is_ok()); // 982..998
    assert_eq!(
        ext(0, 16, 983).check(&v),
        Err(FormatError::ExtentOutOfVolume)
    );
    assert_eq!(ext(0, 1, 1).check(&v), Err(FormatError::ExtentOutOfVolume));
    assert_eq!(
        ext(0, 1, u64::MAX).check(&v),
        Err(FormatError::ExtentOutOfVolume)
    );
    let mut e = ext(0, 1, 5);
    e.birth = 11;
    assert_eq!(e.check(&v), Err(FormatError::BadBirth));
    e.birth = 0;
    assert_eq!(e.check(&v), Err(FormatError::BadBirth));
}

// ---------------------------------------------------------------- domaine

#[test]
fn domain_round_trip_layout_and_rules() {
    let d = Domain {
        cipher: 0,
        key_version: 0,
        limit: 100,
        usage: 100,
        user: 42,
        application: 0x0102_0304_0506_0708,
        kind: DomainKind::Data,
        objects_limit: 0x1112_1314_1516_1718,
        objects: 9,
    };
    let b = d.encode();
    assert_eq!(b.len(), 128);
    assert_eq!(Domain::decode(&b), Ok(d));
    assert_eq!(&b[0..8], &100u64.to_le_bytes());
    assert_eq!(&b[8..16], &100u64.to_le_bytes());
    assert_eq!(&b[16..24], &42u64.to_le_bytes());
    assert_eq!(&b[24..32], &0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(b[32], 3);
    assert!(b[33..40].iter().all(|&x| x == 0));
    // Objets (0.18.0) : limite, puis compte.
    assert_eq!(&b[40..48], &0x1112_1314_1516_1718u64.to_le_bytes());
    assert_eq!(&b[48..56], &9u64.to_le_bytes());
    assert!(b[56..].iter().all(|&x| x == 0));
    let mut over = d;
    over.usage = 101;
    assert_eq!(
        Domain::decode(&over.encode()),
        Err(FormatError::DomainOverLimit)
    );
    let mut over = d;
    over.objects_limit = 8;
    assert_eq!(
        Domain::decode(&over.encode()),
        Err(FormatError::DomainOverLimit)
    );
    let mut at = d;
    at.objects_limit = 9;
    assert_eq!(Domain::decode(&at.encode()), Ok(at));
    let mut b2 = b;
    b2[32] = 5;
    assert_eq!(Domain::decode(&b2), Err(FormatError::BadDomainKind));
    // Chiffrement (0.19.0) : algorithme 1 connu, toute version ; sans
    // algorithme, pas de version ; algorithme 2 inconnu.
    let mut b2 = b;
    b2[33] = 1;
    assert!(Domain::decode(&b2).unwrap().encrypted());
    for (i, v) in [(33usize, 2u8), (36, 1), (39, 1)] {
        let mut b2 = b;
        b2[i] = v;
        assert_eq!(
            Domain::decode(&b2),
            Err(FormatError::UnknownCipher),
            "octet {i}"
        );
    }
    for i in [34usize, 35, 56, 63, 64, 100, 127] {
        let mut b2 = b;
        b2[i] = 1;
        assert_eq!(
            Domain::decode(&b2),
            Err(FormatError::NonZeroReserved),
            "octet {i}"
        );
    }
}

// ---------------------------------------------------------------- noms

#[test]
fn names() {
    assert!(validate_name(b"a").is_ok());
    assert!(validate_name(&[b'x'; 255]).is_ok());
    assert!(validate_name("été".as_bytes()).is_ok());
    for bad in [
        &b""[..],
        b".",
        b"..",
        b"a/b",
        b"a\0b",
        &[0xFF, 0xFE],
        &[b'x'; 256],
    ] {
        assert_eq!(validate_name(bad), Err(FormatError::BadName), "{bad:?}");
    }
    assert!(validate_name(b"...").is_ok());
    assert!(validate_name(b".a").is_ok());
}

/// Mutations v2 de `domain.rs` : le domaine 0 est le système (genre 0,
/// utilisateur 0, application 0, sans limite), et lui seul.
#[test]
fn domain_zero_is_the_system_and_only_it() {
    let system = Domain {
        cipher: 0,
        key_version: 0,
        limit: u64::MAX,
        usage: 3,
        user: 0,
        application: 0,
        kind: DomainKind::System,
        objects_limit: 0,
        objects: 0,
    };
    assert_eq!(check_domain(0, &system), Ok(()));
    for bad in [
        Domain {
            kind: DomainKind::Data,
            ..system
        },
        Domain { user: 1, ..system },
        Domain {
            application: 1,
            ..system
        },
        Domain {
            limit: u64::MAX - 1,
            ..system
        },
        // Le système ne compte ni ne limite ses objets.
        Domain {
            objects_limit: u64::MAX,
            ..system
        },
        Domain {
            objects_limit: 1,
            objects: 1,
            ..system
        },
    ] {
        assert_eq!(
            check_domain(0, &bad),
            Err(FormatError::BadSystemDomain),
            "{bad:?}"
        );
    }
    let app = Domain {
        cipher: 0,
        key_version: 0,
        limit: 10,
        usage: 0,
        user: 1000,
        application: 7,
        kind: DomainKind::Data,
        objects_limit: u64::MAX,
        objects: 4,
    };
    assert_eq!(check_domain(1, &app), Ok(()));
    assert_eq!(check_domain(1, &system), Err(FormatError::BadSystemDomain));
}

/// La marque d'un effacement en cours (0.22.0) n'est pas celle d'un
/// superbloc : rien ne la prend pour un volume, et seule sa tête compte
/// (une écriture coupée entre deux secteurs laisse la fin de l'ancien
/// bloc).
#[test]
fn the_erasing_mark_is_no_superblock_and_is_read_from_its_head() {
    let block = erasing_block();
    assert_ne!(ERASING, MAGIC);
    assert!(is_erasing(&block));
    assert_eq!(claimed_generation(&block), None);
    assert!(Superblock::decode(&block, 0, 64).is_err());
    assert!(block[ERASING.len()..].iter().all(|&byte| byte == 0));
    let mut torn = [0xEE; BLOCK_SIZE];
    torn[..512].copy_from_slice(&block[..512]);
    assert!(is_erasing(&torn));
    assert!(!is_erasing(&[0; BLOCK_SIZE]));
    let mut superblock = [0; BLOCK_SIZE];
    superblock[..MAGIC.len()].copy_from_slice(&MAGIC);
    assert!(!is_erasing(&superblock));
}
