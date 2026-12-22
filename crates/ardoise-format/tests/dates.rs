//! Les dates d'un nœud (0.20.0) : drapeau 1 `DATED` (heures UTC, 0 =
//! inconnue, sans ordre imposé) et fonction incompatible 1 du superbloc.
//! Un nœud d'avant (sans le drapeau) garde sa règle et ses heures ne
//! disent rien : [`ObjectNode::dates`] les rend inconnues.

// Code de test : paniquer est sa façon d'échouer.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use ardoise_format::*;

fn node(created: u64, modified: u64, dated: bool) -> ObjectNode {
    ObjectNode {
        id: 20,
        generation: 3,
        kind: ObjectKind::File,
        domain: 0,
        size: 3,
        created,
        modified,
        parent: OBJ_ROOT,
        blocks: 1,
        dated,
        object_nonce: None,
        content: NodeContent::Inline(b"abc".to_vec()),
    }
}

/// Octets 34..36 du nœud : ses drapeaux.
fn flags(block: &Block) -> u16 {
    u16::from_le_bytes([block[34], block[35]])
}

#[test]
fn the_dates_feature_is_incompatible_bit_one() {
    assert_eq!(INCOMPAT_DATES, 2);
    assert_eq!(KNOWN_INCOMPAT, INCOMPAT_ENCRYPTION | INCOMPAT_DATES);
}

#[test]
fn a_dated_node_carries_flag_one_and_round_trips() {
    let n = node(1_700_000_000_000_000_000, 1_700_000_000_500_000_000, true);
    let b = n.encode().unwrap();
    assert_eq!(flags(&b), 2);
    let back = ObjectNode::decode(&b).unwrap();
    assert_eq!(back, n);
    assert_eq!(
        back.dates(),
        Dates {
            created: Some(1_700_000_000_000_000_000),
            modified: Some(1_700_000_000_500_000_000),
        }
    );
}

#[test]
fn zero_means_unknown_in_a_dated_node() {
    let n = node(0, 0, true);
    let back = ObjectNode::decode(&n.encode().unwrap()).unwrap();
    assert_eq!(back.dates(), Dates::UNKNOWN);
    let n = node(0, 42, true);
    assert_eq!(
        ObjectNode::decode(&n.encode().unwrap()).unwrap().dates(),
        Dates {
            created: None,
            modified: Some(42),
        }
    );
}

#[test]
fn a_dated_node_imposes_no_order_a_clock_may_go_back() {
    // Heure de l'horloge remise en arrière : modification avant création.
    let n = node(2_000, 1_000, true);
    assert!(ObjectNode::decode(&n.encode().unwrap()).is_ok());
}

#[test]
fn a_node_from_before_keeps_its_rule_and_says_nothing() {
    let n = node(5, 6, false);
    let b = n.encode().unwrap();
    assert_eq!(flags(&b), 0);
    let back = ObjectNode::decode(&b).unwrap();
    assert!(!back.dated);
    // Heures d'une horloge sans repère (0.19.0 et avant : depuis le
    // démarrage) : inconnues.
    assert_eq!(back.dates(), Dates::UNKNOWN);
    assert_eq!(node(6, 5, false).encode(), Err(FormatError::BadTimes));
}

#[test]
fn unknown_node_flags_are_refused() {
    let mut b = node(1, 2, true).encode().unwrap();
    for bad in [4u16, 8, 0x8000, 0xFFFF] {
        // La somme est dans le pointeur, pas dans le nœud : rien à refaire.
        b[34..36].copy_from_slice(&bad.to_le_bytes());
        assert_eq!(ObjectNode::decode(&b), Err(FormatError::BadFlags), "{bad}");
    }
}

#[test]
fn an_encrypted_node_may_be_dated() {
    let mut n = node(7, 8, true);
    n.object_nonce = Some([0x5A; OBJECT_NONCE_LEN]);
    n.content = NodeContent::Inline(vec![0; 3 + SEAL_LEN]);
    let b = n.encode().unwrap();
    assert_eq!(flags(&b), 3);
    assert_eq!(ObjectNode::decode(&b).unwrap(), n);
}
