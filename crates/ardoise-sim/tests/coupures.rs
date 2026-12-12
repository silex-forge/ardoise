//! Campagne de coupures de courant : après une coupure à n'importe quel
//! événement, quel que soit le sort des écritures non vidées, le volume se
//! monte, est sain, et vaut exactement l'état d'avant ou l'état d'après la
//! validation en cours. Échecs injectés : lecture seule, jamais de
//! génération partielle.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_core::{Error, FsWriter, Op, WriteOptions};
use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};
use ardoise_sim::model::{Paths, paths_of};
use ardoise_sim::{Event, Limits, SimDisk};
use common::{Overlay, Rng, World, budget, empty, sound, tangled};

/// Une validation dans le journal du disque : événements avant et après,
/// état attendu avant et après.
struct Step {
    before: usize,
    after: usize,
    old: Paths,
    new: Paths,
    /// La validation a répondu.
    ok: bool,
}

/// Valide et inscrit la validation ; rend son verdict.
fn sync(w: &mut World<SimDisk>, steps: &mut Vec<Step>) -> Result<(), Error> {
    let before = w.w.committed().device().events().len();
    let old = w.committed.paths();
    let r = w.w.sync().map(drop);
    match r {
        Ok(()) => w.committed = w.m.clone(),
        Err(Error::NoSpace | Error::QuotaExceeded) => {
            w.w.discard().unwrap();
            w.m = w.committed.clone();
        }
        Err(_) => {}
    }
    steps.push(Step {
        before,
        after: w.w.committed().device().events().len(),
        old,
        // Après un échec, la génération a pu atteindre le disque quand même.
        new: w.m.paths(),
        ok: r.is_ok(),
    });
    r
}

/// Explore toutes les coupures du journal ; rend le nombre d'états vus.
/// Avec `resume`, chaque état est en plus remonté en écriture : une
/// validation de plus y laisse un volume sain.
fn explore(disk: &SimDisk, steps: &[Step], limits: Limits, exhaustive: bool, resume: bool) -> u64 {
    let initial = steps.first().map(|s| s.old.clone()).unwrap_or_default();
    let mut states = 0u64;
    for cut in 0..disk.cuts() {
        let step = steps.iter().find(|s| cut > s.before && cut <= s.after);
        let (old, new) = step.map_or((&initial, &initial), |s| (&s.old, &s.new));
        let cuts = disk.cut_states(cut, limits);
        assert!(
            !exhaustive || cuts.exhaustive(),
            "coupure {cut} échantillonnée"
        );
        cuts.visit(|_, image| {
            let got = sound(image);
            assert!(
                got == *old || got == *new,
                "coupure {cut} : état intermédiaire"
            );
            // Une validation qui a répondu est durable.
            if step.is_some_and(|s| s.ok && cut == s.after) {
                assert!(got == *new, "coupure {cut} : validation perdue");
            }
            if resume {
                let over = Overlay::new(image);
                let mut w = FsWriter::mount(over, WriteOptions::default()).unwrap();
                w.create(OBJ_ROOT, b"reprise", ObjectKind::File, &mut budget())
                    .unwrap();
                w.sync().unwrap();
                let mut after = sound(&w.into_device());
                assert!(after.remove(b"reprise".as_slice()).is_some());
                assert_eq!(after, got);
            }
            states += 1;
        });
    }
    states
}

/// Chaque opération du jalon, une validation après chacune.
fn script(w: &mut World<SimDisk>, steps: &mut Vec<Step>) -> Result<(), Error> {
    let d = w.create(OBJ_ROOT, b"d", true)?;
    sync(w, steps)?;
    let f = w.create(d, b"f", false)?;
    sync(w, steps)?;
    w.write(f, 0, &[1; 100])?;
    sync(w, steps)?;
    w.write(f, 3000, &[2; 200])?;
    sync(w, steps)?;
    w.write(f, 70_000, &[3; 5000])?;
    sync(w, steps)?;
    w.write(f, 4000, &[4; 200])?;
    sync(w, steps)?;
    w.truncate(f, 5000)?;
    sync(w, steps)?;
    w.truncate(f, 20_000)?;
    sync(w, steps)?;
    let g = w.create(OBJ_ROOT, b"g", false)?;
    w.write(g, 0, &[5; 9000])?;
    sync(w, steps)?;
    w.rename((d, b"f"), (OBJ_ROOT, b"h"), false)?;
    sync(w, steps)?;
    w.rename((OBJ_ROOT, b"g"), (OBJ_ROOT, b"h"), true)?;
    sync(w, steps)?;
    let e = w.m.next;
    w.apply(&[
        Op::CreateDir {
            dir: OBJ_ROOT,
            name: b"e",
        },
        Op::Rename {
            from_dir: OBJ_ROOT,
            from_name: b"h",
            to_dir: e,
            to_name: b"h",
            replace: false,
        },
        Op::Truncate { id: g, size: 10 },
        Op::Remove {
            dir: OBJ_ROOT,
            name: b"d",
        },
    ])?;
    sync(w, steps)?;
    w.remove(e, b"h")?;
    sync(w, steps)?;
    let dom = w.w.create_domain(50, 1, 2, DomainKind::Data)?;
    w.w.set_domain(e, dom, &mut budget())?;
    sync(w, steps)?;
    w.remove(OBJ_ROOT, b"e")?;
    sync(w, steps)
}

#[test]
fn every_power_cut_leaves_the_state_before_or_the_state_after() {
    let mut w = World::new(SimDisk::new(empty(128)));
    let mut steps = Vec::new();
    script(&mut w, &mut steps).unwrap();
    assert_eq!(steps.len(), 15);
    assert!(w.m.paths().is_empty());
    // Tout sous-ensemble des écritures non vidées, tout ordre, toute
    // déchirure d'un bloc au secteur : énumération complète exigée.
    let all = Limits {
        max_choices: 1 << 14,
        torn: true,
        seed: 1,
    };
    let disk = w.w.into_device();
    let states = explore(&disk, &steps, all, true, true);
    println!("{} coupures, {states} états", disk.cuts());
    assert!(states > 5000, "{states}");
}

/// Le volume de trois feuilles aux blocs de carte croisés : la validation
/// qui vide une feuille en réécrivant la carte et rend aussitôt le bloc
/// qu'elle lui destinait, puis une validation ordinaire sur la carte
/// remise d'aplomb. Toutes les coupures, énumération complète.
#[test]
fn power_cuts_while_a_map_leaf_is_emptied_and_its_block_given_back() {
    let mut w = World::new(SimDisk::new(tangled()));
    let mut steps = Vec::new();
    let f = w.create(OBJ_ROOT, b"f", false).unwrap();
    w.write(f, 0, &[7; 5000]).unwrap();
    sync(&mut w, &mut steps).unwrap();
    w.remove(OBJ_ROOT, b"f").unwrap();
    sync(&mut w, &mut steps).unwrap();
    let all = Limits {
        max_choices: 1 << 14,
        torn: true,
        seed: 1,
    };
    let disk = w.w.into_device();
    let states = explore(&disk, &steps, all, true, true);
    println!("{} coupures, {states} états", disk.cuts());
    assert!(states > 300, "{states}");
}

#[test]
fn random_sequences_survive_power_cuts() {
    let limits = Limits {
        max_choices: 40,
        torn: true,
        seed: 5,
    };
    let mut states = 0;
    for (seed, blocks) in [(1u64, 96u64), (2, 96), (3, 512), (4, 512), (5, 2048)] {
        let mut w = World::new(SimDisk::new(empty(blocks)));
        let mut steps = Vec::new();
        let mut rng = Rng(seed);
        if seed % 2 == 1 {
            w.quota(30);
            sync(&mut w, &mut steps).unwrap();
        }
        for _ in 0..12 {
            for _ in 0..=rng.below(4) {
                w.random(&mut rng);
            }
            sync(&mut w, &mut steps).unwrap_or_default();
        }
        states += explore(&w.w.into_device(), &steps, limits, false, false);
    }
    assert!(states > 5000, "{states}");
}

#[test]
fn a_failed_write_or_flush_leaves_a_read_only_volume_and_no_partial_generation() {
    let count = |disk: &SimDisk, flush: bool| {
        let events = disk.events().iter();
        events.filter(|e| (**e == Event::Flush) == flush).count() as u64
    };
    let mut w = World::new(SimDisk::new(empty(128)));
    script(&mut w, &mut Vec::new()).unwrap();
    let disk = w.w.into_device();
    let (writes, flushes) = (count(&disk, false), count(&disk, true));
    assert_eq!(flushes, 30);
    let limits = Limits {
        max_choices: 6,
        torn: false,
        seed: 9,
    };
    let mut seen = [0u64; 2];
    for (flush, n) in (0..writes)
        .map(|n| (false, n))
        .chain((0..flushes).map(|n| (true, n)))
    {
        let mut disk = SimDisk::new(empty(128));
        if flush {
            disk.fail_flush_number(n);
        } else {
            disk.fail_write_number(n);
        }
        let mut w = World::new(disk);
        let mut steps = Vec::new();
        assert_eq!(script(&mut w, &mut steps), Err(Error::Io));
        // Lecture seule ; la génération précédente reste la dernière.
        assert!(w.w.read_only());
        assert_eq!(paths_of(&w.w).unwrap(), w.committed.paths());
        let refused = w.w.create(OBJ_ROOT, b"x", ObjectKind::File, &mut budget());
        assert_eq!(refused, Err(Error::ReadOnly));
        assert_eq!(w.w.sync(), Err(Error::ReadOnly));
        let disk = w.w.into_device();
        // Si tout ce qui a été écrit arrive, c'est l'une ou l'autre.
        let got = sound(&disk.current());
        let last = steps.last().unwrap();
        seen[usize::from(got == last.new && last.new != last.old)] += 1;
        assert!(got == last.old || got == last.new);
        explore(&disk, &steps, limits, false, false);
    }
    // Les deux issues existent : l'échec avant le superbloc garde l'état
    // d'avant, l'échec du dernier vidage peut laisser celui d'après.
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}
