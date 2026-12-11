//! Campagnes courtes et déterministes de chaque cible, et couverture des
//! mutations ciblées : chaque structure de l'image voit ses champs mutés.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;

use ardoise_fuzz::rng::Rng;
use ardoise_fuzz::targets::{TARGETS, run};

fn campaign(
    target: &str,
    seed: u64,
    cases: u64,
) -> (BTreeMap<String, u64>, BTreeMap<&'static str, u64>) {
    let mut rng = Rng::new(seed);
    let mut labels = BTreeMap::new();
    let mut fields = BTreeMap::new();
    for _ in 0..cases {
        let o = run(target, rng.next_u64());
        *labels.entry(o.label).or_default() += 1;
        if let Some(f) = o.field {
            *fields.entry(f).or_default() += 1;
        }
    }
    (labels, fields)
}

#[test]
fn every_target_runs_clean() {
    let cases = if cfg!(miri) { 1 } else { 150 };
    for t in TARGETS {
        let (labels, _) = campaign(t, 0xC0FFEE, cases);
        assert_eq!(labels.values().sum::<u64>(), cases, "{t}");
    }
}

#[test]
fn decoders_see_both_acceptance_and_many_refusals() {
    if cfg!(miri) {
        return;
    }
    for t in ["superblock", "node", "tree_node"] {
        let (labels, _) = campaign(t, 0xBEEF, 600);
        assert!(labels.contains_key("accepted"), "{t} : {labels:?}");
        let refusals = labels
            .keys()
            .filter(|k| *k != "accepted" && *k != "empty")
            .count();
        assert!(refusals >= 6, "{t} : {labels:?}");
        // Aucune issue ne prend plus des trois quarts des cas.
        let max = labels.values().max().copied().unwrap_or(0);
        assert!(max * 4 <= 600 * 3, "{t} : {labels:?}");
    }
}

#[test]
fn image_mutations_cover_every_structure() {
    if cfg!(miri) {
        return;
    }
    let (labels, fields) = campaign("image", 0xD15C, 2500);
    // Chaque famille de structures est atteinte.
    for family in [
        "superblock.",
        "superblock.object_table.",
        "superblock.space_map.",
        "object_table.entry.",
        "object_table.null_entry",
        "space_map.entry.",
        "bitmap.",
        "data.",
        "node.header.",
        "node.extent.",
        "node.dir_root.",
        "domain.",
        "dir_tree.header.",
        "dir_tree.leaf.",
        "dir_tree.inner.",
        "extent_tree.header.",
        "extent_tree.leaf.",
        "graft.pointer",
        "graft.extent",
        "object_table.header.",
        "space_map.header.",
        "bitmap.header.",
    ] {
        assert!(
            fields.keys().any(|k| k.starts_with(family)),
            "famille {family} jamais mutée : {fields:?}"
        );
    }
    assert!(fields.len() >= 100, "{} champs seulement", fields.len());
    assert!(labels.contains_key("accepted"));
    assert!(labels.len() >= 15, "{labels:?}");
}
