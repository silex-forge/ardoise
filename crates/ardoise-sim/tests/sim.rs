//! Disque simulé : journal des écritures et des vidages, états possibles
//! après une coupure, échecs injectés.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use ardoise_core::{BlockDevice, BlockDeviceMut, IoError, MemDevice};
use ardoise_format::{BLOCK_SIZE, Block};
use ardoise_sim::{CutKind, Event, Limits, SECTOR, SimDisk};

fn filled(byte: u8) -> Block {
    [byte; BLOCK_SIZE]
}

fn disk(blocks: u64) -> SimDisk {
    SimDisk::new(MemDevice::new(blocks))
}

fn first_byte(image: &MemDevice, index: u64) -> u8 {
    image.block(index).map_or(0xEE, |b| b[0])
}

const ALL: Limits = Limits {
    max_choices: 1 << 16,
    torn: true,
    seed: 7,
};

#[test]
fn reads_see_the_latest_write_before_any_flush() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.write_block(1, &filled(2)).unwrap();
    let mut b = [0u8; BLOCK_SIZE];
    d.read_block(1, &mut b).unwrap();
    assert_eq!(b, filled(2));
    assert_eq!(d.block_count(), 4);
    assert_eq!(d.current().block(1), Some(&filled(2)));
}

#[test]
fn out_of_range_accesses_fail_and_are_not_logged() {
    let mut d = disk(4);
    assert_eq!(d.write_block(4, &filled(1)), Err(IoError));
    let mut b = [0u8; BLOCK_SIZE];
    assert_eq!(d.read_block(4, &mut b), Err(IoError));
    assert!(d.events().is_empty());
}

#[test]
fn the_log_records_writes_and_flushes_in_order() {
    let mut d = disk(4);
    d.write_block(2, &filled(5)).unwrap();
    d.flush().unwrap();
    d.write_block(3, &filled(6)).unwrap();
    let kinds: Vec<_> = d
        .events()
        .iter()
        .map(|e| match e {
            Event::Write { index, data } => (Some(*index), data[0]),
            Event::Flush => (None, 0),
        })
        .collect();
    assert_eq!(kinds, [(Some(2), 5), (None, 0), (Some(3), 6)]);
    assert_eq!(d.cuts(), 4);
}

#[test]
fn a_cut_before_any_event_leaves_only_the_initial_image() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    let states: Vec<_> = d.cut_states(0, ALL).collect();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].kind, CutKind::Mixed);
    assert_eq!(states[0].image, MemDevice::new(4));
}

#[test]
fn a_cut_beyond_the_log_yields_nothing() {
    let d = disk(4);
    assert_eq!(d.cut_states(1, ALL).count(), 0);
    assert_eq!(d.cut_states(usize::MAX, ALL).count(), 0);
}

#[test]
fn flushed_writes_survive_and_pending_ones_may_be_lost_or_torn() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.flush().unwrap();
    d.write_block(2, &filled(2)).unwrap();
    let states: Vec<_> = d.cut_states(3, ALL).collect();
    // Perdue, arrivée, puis 7 déchirures (1 à 7 secteurs sur 8).
    assert_eq!(states.len(), 2 + 7);
    for s in &states {
        assert_eq!(first_byte(&s.image, 1), 1, "écriture vidée perdue");
    }
    assert_eq!(first_byte(&states[0].image, 2), 0);
    assert_eq!(first_byte(&states[1].image, 2), 2);
    let torn: Vec<_> = states.iter().filter(|s| s.kind == CutKind::Torn).collect();
    assert_eq!(torn.len(), 7);
    for (t, s) in (1..8).zip(&torn) {
        let b = s.image.block(2).unwrap();
        assert!(
            b[..t * SECTOR].iter().all(|&x| x == 2),
            "{t} secteurs neufs"
        );
        assert!(b[t * SECTOR..].iter().all(|&x| x == 0), "reste ancien");
    }
}

#[test]
fn a_cut_right_after_a_flush_has_a_single_state() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.flush().unwrap();
    let states: Vec<_> = d.cut_states(2, ALL).collect();
    assert_eq!(states.len(), 1);
    assert_eq!(first_byte(&states[0].image, 1), 1);
}

#[test]
fn reordering_lets_an_earlier_write_to_the_same_block_win() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.write_block(1, &filled(2)).unwrap();
    let limits = Limits { torn: false, ..ALL };
    let mut seen: Vec<u8> = d
        .cut_states(2, limits)
        .map(|s| first_byte(&s.image, 1))
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, [0, 1, 2]);
}

#[test]
fn identical_pending_values_are_one_choice() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.write_block(1, &filled(1)).unwrap();
    let limits = Limits { torn: false, ..ALL };
    assert_eq!(d.cut_states(2, limits).count(), 2);
}

#[test]
fn independent_pending_blocks_give_every_combination() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.write_block(3, &filled(3)).unwrap();
    let limits = Limits { torn: false, ..ALL };
    let mut seen: Vec<(u8, u8)> = d
        .cut_states(2, limits)
        .map(|s| (first_byte(&s.image, 1), first_byte(&s.image, 3)))
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, [(0, 0), (0, 3), (1, 0), (1, 3)]);
}

#[test]
fn a_cut_in_the_middle_ignores_later_events() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.write_block(2, &filled(2)).unwrap();
    let limits = Limits { torn: false, ..ALL };
    for s in d.cut_states(1, limits) {
        assert_eq!(first_byte(&s.image, 2), 0);
    }
    assert_eq!(d.cut_states(1, limits).count(), 2);
}

#[test]
fn too_many_combinations_are_sampled_within_the_budget() {
    let mut d = disk(16);
    for i in 0..12u8 {
        d.write_block(u64::from(i), &filled(i + 1)).unwrap();
    }
    let limits = Limits {
        max_choices: 64,
        torn: false,
        seed: 3,
    };
    let states: Vec<_> = d.cut_states(12, limits).collect();
    assert_eq!(states.len(), 64);
    // Toujours : tout perdu d'abord, tout arrivé ensuite.
    assert_eq!(states[0].image, MemDevice::new(16));
    assert_eq!(states[1].image, d.current());
    for s in &states {
        for i in 0..12u8 {
            let v = first_byte(&s.image, u64::from(i));
            assert!(v == 0 || v == i + 1, "valeur impossible {v}");
        }
    }
    // Déterministe à graine égale, différent à graine différente.
    let again: Vec<_> = d.cut_states(12, limits).map(|s| s.image).collect();
    assert!(states.iter().map(|s| &s.image).eq(again.iter()));
    let other: Vec<_> = d
        .cut_states(12, Limits { seed: 4, ..limits })
        .map(|s| s.image)
        .collect();
    assert!(!states.iter().map(|s| &s.image).eq(other.iter()));
    // L'échantillon n'est pas fait que des deux extrêmes.
    let distinct = states
        .iter()
        .filter(|s| s.image != states[0].image && s.image != states[1].image)
        .count();
    assert!(distinct > 50, "{distinct}");
}

#[test]
fn exactly_the_budget_is_still_exhaustive() {
    let mut d = disk(8);
    for i in 0..6u8 {
        d.write_block(u64::from(i), &filled(i + 1)).unwrap();
    }
    let limits = Limits {
        max_choices: 64,
        torn: false,
        seed: 3,
    };
    let mut images: Vec<_> = d
        .cut_states(6, limits)
        .map(|s| s.image.to_bytes())
        .collect();
    assert_eq!(images.len(), 64);
    images.sort();
    images.dedup();
    assert_eq!(images.len(), 64, "les 2⁶ combinaisons, chacune une fois");
}

#[test]
fn a_zero_budget_still_yields_the_lost_state() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    let limits = Limits {
        max_choices: 0,
        torn: false,
        seed: 0,
    };
    let states: Vec<_> = d.cut_states(1, limits).collect();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].image, MemDevice::new(4));
}

#[test]
fn torn_writes_tear_every_pending_value() {
    let mut d = disk(4);
    d.write_block(1, &filled(1)).unwrap();
    d.write_block(1, &filled(2)).unwrap();
    d.write_block(2, &filled(3)).unwrap();
    let torn: Vec<_> = d
        .cut_states(3, ALL)
        .filter(|s| s.kind == CutKind::Torn)
        .collect();
    assert_eq!(torn.len(), 3 * 7);
    // Une déchirure ne touche qu'un bloc : les autres restent anciens.
    for s in &torn {
        let changed = (0..4)
            .filter(|&i| s.image.block(i) != Some(&[0u8; BLOCK_SIZE]))
            .count();
        assert_eq!(changed, 1);
    }
}

#[test]
fn an_injected_write_failure_lands_nothing() {
    let mut d = disk(4);
    d.fail_write_number(1);
    d.write_block(0, &filled(1)).unwrap();
    assert_eq!(d.write_block(1, &filled(2)), Err(IoError));
    d.write_block(2, &filled(3)).unwrap();
    assert_eq!(d.events().len(), 2);
    assert_eq!(first_byte(&d.current(), 1), 0);
    assert_eq!(first_byte(&d.current(), 2), 3);
}

#[test]
fn an_injected_flush_failure_makes_nothing_durable() {
    let mut d = disk(4);
    d.fail_flush_number(0);
    d.write_block(1, &filled(1)).unwrap();
    assert_eq!(d.flush(), Err(IoError));
    assert_eq!(d.events().len(), 1);
    let limits = Limits { torn: false, ..ALL };
    let lost = d
        .cut_states(1, limits)
        .any(|s| first_byte(&s.image, 1) == 0);
    assert!(lost, "le vidage en échec n'a rien promis");
    // Le vidage suivant réussit.
    d.flush().unwrap();
    assert_eq!(d.cut_states(2, limits).count(), 1);
}

/// Masque des blocs arrivés (bit i : bloc i neuf) des états échantillonnés.
fn sampled_masks(seed: u64) -> Vec<u16> {
    let mut d = disk(16);
    for i in 0..12u8 {
        d.write_block(u64::from(i), &filled(i + 1)).unwrap();
    }
    let limits = Limits {
        max_choices: 10,
        torn: false,
        seed,
    };
    d.cut_states(12, limits)
        .skip(2)
        .map(|s| {
            (0..12u16)
                .filter(|&i| first_byte(&s.image, u64::from(i)) != 0)
                .fold(0, |m, i| m | 1 << i)
        })
        .collect()
}

/// L'échantillon est reproductible à l'état près : une coupure en défaut
/// se rejoue à partir de (graine, coupure, rang). Valeurs relevées une fois
/// (xorshift64*, état `(graine ^ coupure·φ) | 1`).
#[test]
fn the_sample_is_pinned_by_seed_and_cut() {
    assert_eq!(
        sampled_masks(3),
        [617, 2978, 3064, 1422, 290, 2720, 74, 1683]
    );
    // Graine qui annule le mélange de la coupure : l'état vaut 1, jamais 0
    // (un état nul figerait le générateur).
    let cancel = 12u64.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 1;
    assert_eq!(
        sampled_masks(cancel),
        [751, 910, 2824, 1979, 888, 2243, 128, 3966]
    );
}

#[test]
fn the_sample_spreads_over_old_and_new_values() {
    let mut d = disk(16);
    for i in 0..12u8 {
        d.write_block(u64::from(i), &filled(i + 1)).unwrap();
    }
    let limits = Limits {
        max_choices: 258,
        torn: false,
        seed: 11,
    };
    let mut arrived = [0u32; 12];
    for s in d.cut_states(12, limits).skip(2) {
        for (i, n) in arrived.iter_mut().enumerate() {
            if first_byte(&s.image, i as u64) != 0 {
                *n += 1;
            }
        }
    }
    // 256 tirages : chaque bloc arrive à peu près une fois sur deux.
    for n in arrived {
        assert!((80..=176).contains(&n), "{arrived:?}");
    }
}

/// `visit` présente les mêmes états que l'itérateur, dans le même ordre,
/// énumérés ou échantillonnés, et remet le volume entre deux états.
#[test]
fn visiting_in_place_shows_the_same_states_as_the_iterator() {
    let mut d = disk(6);
    d.write_block(1, &filled(1)).unwrap();
    d.flush().unwrap();
    d.write_block(1, &filled(2)).unwrap();
    d.write_block(3, &filled(3)).unwrap();
    d.write_block(1, &filled(4)).unwrap();
    d.write_block(5, &filled(5)).unwrap();
    for max_choices in [2, 1 << 10] {
        let limits = Limits {
            max_choices,
            torn: true,
            seed: 7,
        };
        for cut in 0..d.cuts() {
            let listed: Vec<(CutKind, MemDevice)> = d
                .cut_states(cut, limits)
                .map(|s| (s.kind, s.image))
                .collect();
            let mut visited = Vec::new();
            d.cut_states(cut, limits)
                .visit(|kind, image| visited.push((kind, image.clone())));
            assert!(!listed.is_empty());
            assert_eq!(visited, listed, "coupure {cut}");
        }
    }
}
