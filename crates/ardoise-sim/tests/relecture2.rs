//! Relecture n° 2 : essais hors du scénario de l'auteur.
//! À copier dans `crates/ardoise-sim/tests/relecture2.rs`.
#![allow(
    unsafe_code,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::panic,
    clippy::print_stdout,
    clippy::too_many_lines,
    missing_docs
)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use ardoise_core::{
    BlockDevice, BuildOptions, Dir, Entry, Error, FsWriter, MemDevice, WriteOptions, build,
};
use ardoise_core::{BlockDeviceMut, Budget, Filesystem, Op};
use ardoise_format::{DomainKind, NodeContent, OBJ_ROOT, ObjectKind, ObjectNode};
use ardoise_sim::model::Paths;
use ardoise_sim::{Limits, SimDisk};
use common::{Rng, World, budget, empty, sound};

/// Valide ; sur `NoSpace`, abandonne. Rend vrai si validé.
fn try_sync(w: &mut World<MemDevice>) -> bool {
    match w.w.sync() {
        Ok(_) => {
            w.committed = w.m.clone();
            true
        }
        Err(Error::NoSpace | Error::QuotaExceeded) => {
            w.w.discard().unwrap();
            w.m = w.committed.clone();
            false
        }
        Err(e) => panic!("validation : {e:?}"),
    }
}

/// A. Un volume rempli par le domaine système (celui de la racine, donc de
/// tout ce que `ardoise put` écrit) accepte-t-il encore une suppression ?
#[test]
fn a_volume_filled_through_the_root_domain_can_still_delete() {
    for blocks in [64u64, 128, 256, 1024] {
        let mut w = World::new(empty(blocks));
        let mut names = Vec::new();
        let mut n = 0u64;
        for size in [16usize, 8, 4, 2, 1, 0] {
            loop {
                let name = format!("f{n}");
                n += 1;
                let ok = w
                    .create(OBJ_ROOT, name.as_bytes(), false)
                    .and_then(|f| {
                        if size == 0 {
                            Ok(())
                        } else {
                            w.write(f, 0, &vec![7u8; size * 4096])
                        }
                    })
                    .is_ok();
                if !ok {
                    // Opération refusée : rien en attente de sa part.
                    let _ = w.w.discard();
                    w.m = w.committed.clone();
                    break;
                }
                if !try_sync(&mut w) {
                    break;
                }
                names.push(name);
            }
        }
        let sb = *w.w.committed().superblock();
        println!(
            "{blocks} blocs : {} occupés, réserve {}, {} fichiers",
            sb.used_blocks,
            sb.reserved_blocks,
            names.len()
        );
        sound(&w.w.committed().device().clone());
        // Toute suppression doit passer.
        let victim = names.first().unwrap();
        w.remove(OBJ_ROOT, victim.as_bytes()).unwrap();
        let r = w.w.sync();
        assert!(
            r.is_ok(),
            "{blocks} blocs, {} occupés : suppression refusée ({r:?}) — volume bloqué plein",
            sb.used_blocks
        );
    }
}

/// B. Opérations aléatoires sur de très petits volumes, presque pleins,
/// fragmentés ; chaque validation est vérifiée par `check` et le modèle.
#[test]
fn random_operations_on_tiny_nearly_full_volumes() {
    let mut syncs = 0u64;
    let mut refused = 0u64;
    for blocks in [64u64, 65, 68, 80, 130, 333] {
        for seed in 1..=6u64 {
            let mut w = World::new(empty(blocks));
            let mut rng = Rng(seed * 7919 + blocks);
            if seed % 3 == 0 {
                w.quota(blocks / 3);
                w.sync();
            }
            for _ in 0..250 {
                w.random(&mut rng);
                w.same();
                if rng.below(3) == 0 {
                    w.sync();
                    syncs += 1;
                }
            }
            w.sync();
            refused += w.refused;
            assert!(!w.w.read_only(), "{blocks} blocs, graine {seed}");
        }
    }
    println!("{syncs} validations, {refused} refus");
}

/// B2. Après `NoSpace` à la validation, l'écrivain reste utilisable sans
/// `discard` : on supprime puis on revalide, et le résultat est sain.
#[test]
fn after_no_space_at_sync_removing_then_syncing_again_is_sound() {
    let mut hits = 0u64;
    for blocks in [64u64, 96] {
        for seed in 1..=4u64 {
            let mut w = World::new(empty(blocks));
            let mut rng = Rng(seed * 104_729 + blocks);
            for _ in 0..150 {
                w.random(&mut rng);
                if rng.below(3) != 0 {
                    continue;
                }
                match w.w.sync() {
                    Ok(_) => {}
                    Err(Error::NoSpace | Error::QuotaExceeded) => {
                        hits += 1;
                        // Sans abandonner : supprimer des fichiers en attente
                        // jusqu'à ce que la validation passe.
                        let mut done = false;
                        for _ in 0..12 {
                            let files: Vec<(u64, Vec<u8>)> =
                                w.m.paths()
                                    .keys()
                                    .filter(|p| !p.contains(&b'/'))
                                    .map(|p| (OBJ_ROOT, p.clone()))
                                    .collect();
                            for (dir, name) in files {
                                let _ = w.remove(dir, &name);
                            }
                            for _ in 0..3 {
                                // Vide les dossiers au hasard.
                                let before = w.m.clone();
                                let _ = before;
                                w.random(&mut rng);
                            }
                            match w.w.sync() {
                                Ok(_) => {
                                    done = true;
                                    break;
                                }
                                Err(Error::NoSpace | Error::QuotaExceeded) => {}
                                Err(e) => panic!("{blocks} blocs, graine {seed} : {e:?}"),
                            }
                        }
                        if !done {
                            w.w.discard().unwrap();
                            w.m = w.committed.clone();
                            continue;
                        }
                    }
                    Err(e) => panic!("{blocks} blocs, graine {seed} : {e:?}"),
                }
                w.committed = w.m.clone();
                assert_eq!(
                    sound(&w.w.committed().device().clone()),
                    w.m.paths(),
                    "{blocks} blocs, graine {seed}"
                );
                w.same();
            }
        }
    }
    // Le plancher des libérations rend ce refus rare : le provoquer.
    // Soixante fichiers d'un bloc vidés dans la même validation demandent
    // soixante nœuds neufs à un volume qui n'a plus que son plancher ; en
    // supprimer assez, sans abandonner, la fait passer.
    let mut w = World::new(empty(1024));
    let mut rng = Rng(11);
    let names = fill(&mut w, "f", 1, 16, &mut rng);
    fill(&mut w, "g", 0, 1, &mut rng);
    assert!(names.len() > 300, "{}", names.len());
    let names = &names[..60];
    for name in names {
        let (f, _) = w.w.lookup(OBJ_ROOT, name, &mut budget()).unwrap();
        w.truncate(f, 0).unwrap();
    }
    let mut left = names.len();
    loop {
        match w.w.sync() {
            Ok(_) => break,
            Err(Error::NoSpace) => hits += 1,
            Err(e) => panic!("{e:?}"),
        }
        assert!(left > 0);
        for name in names.iter().take(left).rev().take(10) {
            w.remove(OBJ_ROOT, name).unwrap();
        }
        left = left.saturating_sub(10);
    }
    assert!(left < names.len() && left > 0, "{left}");
    w.committed = w.m.clone();
    assert_eq!(sound(w.w.committed().device()), w.m.paths());
    w.same();
    println!("{hits} validations refusées puis reprises");
    assert!(hits > 1);
}

struct Step {
    before: usize,
    after: usize,
    old: Paths,
    new: Paths,
    ok: bool,
}

fn sim_sync(w: &mut World<SimDisk>, steps: &mut Vec<Step>) {
    let before = w.w.committed().device().events().len();
    let old = w.committed.paths();
    let r = w.w.sync().map(drop);
    match r {
        Ok(()) => w.committed = w.m.clone(),
        Err(Error::NoSpace | Error::QuotaExceeded) => {
            w.w.discard().unwrap();
            w.m = w.committed.clone();
        }
        Err(e) => panic!("{e:?}"),
    }
    steps.push(Step {
        before,
        after: w.w.committed().device().events().len(),
        old,
        new: w.m.paths(),
        ok: r.is_ok(),
    });
}

fn explore(disk: &SimDisk, steps: &[Step], limits: Limits, what: &str) -> u64 {
    let initial = steps.first().map(|s| s.old.clone()).unwrap_or_default();
    let mut states = 0u64;
    for cut in 0..disk.cuts() {
        let step = steps.iter().find(|s| cut > s.before && cut <= s.after);
        let (old, new) = step.map_or((&initial, &initial), |s| (&s.old, &s.new));
        for state in disk.cut_states(cut, limits) {
            let got = sound(&state.image);
            assert!(
                got == *old || got == *new,
                "{what}, coupure {cut} : état intermédiaire"
            );
            if step.is_some_and(|s| s.ok && cut == s.after) {
                assert!(got == *new, "{what}, coupure {cut} : validation perdue");
            }
            // Reprise en écriture sur l'état d'après coupure.
            let mut w = FsWriter::mount(state.image, WriteOptions::default()).unwrap();
            let made = w.create(OBJ_ROOT, b"reprise", ObjectKind::File, &mut budget());
            match made.and_then(|_| w.sync().map(drop)) {
                Ok(()) => {
                    let mut after = sound(&w.into_device());
                    assert!(after.remove(b"reprise".as_slice()).is_some());
                    assert_eq!(after, got, "{what}, coupure {cut}");
                }
                Err(Error::NoSpace | Error::QuotaExceeded | Error::Exists) => {}
                Err(e) => panic!("{what}, coupure {cut} : reprise {e:?}"),
            }
            states += 1;
        }
    }
    states
}

/// C. Coupures sur des suites aléatoires, volumes presque pleins, avec
/// reprise en écriture sur chaque état (l'auteur ne reprend pas sur ses
/// suites aléatoires).
#[test]
fn power_cuts_on_nearly_full_fragmented_volumes_with_resume() {
    let limits = Limits {
        max_choices: 10,
        torn: true,
        seed: 11,
    };
    let mut states = 0u64;
    for blocks in [64u64, 96] {
        for seed in 1..=2u64 {
            let mut w = World::new(SimDisk::new(empty(blocks)));
            let mut steps = Vec::new();
            let mut rng = Rng(seed * 31_337 + blocks);
            for _ in 0..14 {
                for _ in 0..=rng.below(5) {
                    w.random(&mut rng);
                }
                sim_sync(&mut w, &mut steps);
            }
            let what = format!("{blocks} blocs, graine {seed}");
            states += explore(&w.w.into_device(), &steps, limits, &what);
        }
    }
    println!("{states} états");
}

/// D. Renommage par-dessus un gros fichier, suppression d'un fichier en
/// cours d'écriture, validations enchaînées : énumération complète.
#[test]
fn power_cuts_on_replace_of_a_large_file_and_remove_while_writing() {
    let mut w = World::new(SimDisk::new(empty(1024)));
    let mut steps = Vec::new();
    let a = w.create(OBJ_ROOT, b"a", false).unwrap();
    // Plus de 96 étendues : arbre d'étendues (blocs épars).
    for i in 0..100u64 {
        w.write(a, i * 2 * 16 * 4096, &[i as u8 + 1; 4096]).unwrap();
    }
    sim_sync(&mut w, &mut steps);
    let b = w.create(OBJ_ROOT, b"b", false).unwrap();
    w.write(b, 0, &[9; 40_000]).unwrap();
    sim_sync(&mut w, &mut steps);
    // Remplacement de l'arbre par le petit.
    w.rename((OBJ_ROOT, b"b"), (OBJ_ROOT, b"a"), true).unwrap();
    sim_sync(&mut w, &mut steps);
    // Écriture puis suppression dans la même validation, puis l'inverse.
    let c = w.create(OBJ_ROOT, b"c", false).unwrap();
    w.write(c, 0, &[3; 70_000]).unwrap();
    sim_sync(&mut w, &mut steps);
    w.write(c, 5000, &[4; 9000]).unwrap();
    w.truncate(c, 6000).unwrap();
    w.remove(OBJ_ROOT, b"c").unwrap();
    let c2 = w.create(OBJ_ROOT, b"c", false).unwrap();
    w.write(c2, 100_000, &[5; 10]).unwrap();
    sim_sync(&mut w, &mut steps);
    w.truncate(c2, 3000).unwrap();
    sim_sync(&mut w, &mut steps);
    w.truncate(c2, 200_000).unwrap();
    w.write(c2, 3072, &[6; 1]).unwrap();
    sim_sync(&mut w, &mut steps);
    w.remove(OBJ_ROOT, b"a").unwrap();
    w.remove(OBJ_ROOT, b"c").unwrap();
    sim_sync(&mut w, &mut steps);
    assert!(steps.iter().all(|s| s.ok));
    let limits = Limits {
        max_choices: 64,
        torn: true,
        seed: 3,
    };
    let states = explore(&w.w.into_device(), &steps, limits, "remplacement");
    println!("{states} états");
}

/// A2. Même volume, rempli ensuite bloc par bloc (un ajout de 4 Kio coûte
/// moins de blocs neufs qu'une suppression) : `rm` passe-t-il encore ?
#[test]
fn a_volume_filled_block_by_block_can_still_delete() {
    for blocks in [64u64, 256, 1024] {
        let mut w = World::new(empty(blocks));
        let f = w.create(OBJ_ROOT, b"gros", false).unwrap();
        let g = w.create(OBJ_ROOT, b"petit", false).unwrap();
        w.write(g, 0, &[1; 10]).unwrap();
        assert!(try_sync(&mut w));
        let mut at = 0u64;
        for step in [64u64, 16, 4, 1] {
            loop {
                let ok = w
                    .write(f, at * 4096, &vec![7u8; (step * 4096) as usize])
                    .is_ok();
                if !ok {
                    let _ = w.w.discard();
                    w.m = w.committed.clone();
                    break;
                }
                if !try_sync(&mut w) {
                    break;
                }
                at += step;
            }
        }
        let sb = *w.w.committed().superblock();
        let free = sb.total_blocks - sb.used_blocks;
        sound(&w.w.committed().device().clone());
        // Supprimer le petit fichier : six blocs neufs à écrire.
        w.remove(OBJ_ROOT, b"petit").unwrap();
        let rm = w.w.sync().map(drop);
        println!(
            "{blocks} blocs : {} occupés, {free} libres, réserve {} ; rm petit : {rm:?}",
            sb.used_blocks, sb.reserved_blocks
        );
        if rm.is_err() {
            w.w.discard().unwrap();
            // Supprimer le gros : même verdict ?
            w.w.remove(OBJ_ROOT, b"gros", &mut budget()).unwrap();
            let big = w.w.sync().map(drop);
            println!("  rm gros : {big:?}");
            if big.is_err() {
                w.w.discard().unwrap();
                w.w.truncate(f, 0, &mut budget()).unwrap();
                println!("  truncate gros à 0 : {:?}", w.w.sync().map(drop));
            }
        }
        assert!(
            rm.is_ok(),
            "{blocks} blocs : suppression refusée sur volume plein"
        );
    }
}

/// E. Carte d'espace à quatre feuilles : l'allocateur fait plusieurs tours
/// du volume, les feuilles du milieu se vident et se remplissent.
#[test]
fn a_four_leaf_space_map_survives_laps_of_the_allocator() {
    let blocks = 3 * 32_512 + 2_000;
    let mut w = World::new(empty(blocks));
    let mut rng = Rng(77);
    let chunk = vec![0xA5u8; 1 << 20];
    let mut syncs = 0u64;
    for lap in 0..230u64 {
        let name = format!("lest{}", lap % 3);
        let f = w.create(OBJ_ROOT, name.as_bytes(), false).unwrap();
        // De 1 à 8 Mio : le curseur avance d'autant.
        for i in 0..=(lap % 8) {
            w.write(f, i << 20, &chunk).unwrap();
        }
        assert!(try_sync(&mut w), "tour {lap}");
        for _ in 0..rng.below(4) {
            w.random(&mut rng);
        }
        assert!(try_sync(&mut w), "tour {lap}");
        w.remove(OBJ_ROOT, name.as_bytes()).unwrap();
        assert!(try_sync(&mut w), "tour {lap}");
        syncs += 3;
        if lap % 23 == 0 {
            assert_eq!(
                sound(&w.w.committed().device().clone()),
                w.m.paths(),
                "tour {lap}"
            );
        }
    }
    assert_eq!(sound(&w.w.committed().device().clone()), w.m.paths());
    println!("{syncs} validations sur {blocks} blocs");
}

/// A3. Volume rempli par des fichiers vides puis par un bloc dans chacun :
/// reste-t-il une seule opération qui libère de la place ?
#[test]
fn a_full_volume_is_not_stuck_forever() {
    for blocks in [64u64, 256, 1024] {
        let mut w = World::new(empty(blocks));
        let mut ids = Vec::new();
        loop {
            let name = format!("f{}", ids.len());
            match w.create(OBJ_ROOT, name.as_bytes(), false) {
                Ok(id) if try_sync(&mut w) => ids.push((id, name)),
                _ => {
                    let _ = w.w.discard();
                    w.m = w.committed.clone();
                    break;
                }
            }
        }
        let free = |w: &World<MemDevice>| {
            let sb = w.w.committed().superblock();
            sb.total_blocks - sb.used_blocks
        };
        let after_creates = free(&w);
        // Un bloc dans chaque fichier vide, tant que ça passe.
        let mut filled = 0u64;
        for (id, _) in &ids {
            if w.write(*id, 0, &[7; 4096]).is_ok() && try_sync(&mut w) {
                filled += 1;
            } else {
                let _ = w.w.discard();
                w.m = w.committed.clone();
            }
        }
        let left = free(&w);
        sound(&w.w.committed().device().clone());
        // Toute opération qui libère : suppression, puis troncature à zéro.
        let mut rm_ok = 0u64;
        let mut cut_ok = 0u64;
        for (id, name) in &ids {
            w.w.remove(OBJ_ROOT, name.as_bytes(), &mut budget())
                .unwrap();
            let r = w.w.sync();
            w.w.discard().unwrap();
            if r.is_ok() {
                rm_ok += 1;
                break;
            }
            assert_eq!(r, Err(Error::NoSpace));
            w.w.truncate(*id, 0, &mut budget()).unwrap();
            let r = w.w.sync();
            w.w.discard().unwrap();
            if r.is_ok() {
                cut_ok += 1;
                break;
            }
            assert_eq!(r, Err(Error::NoSpace));
        }
        println!(
            "{blocks} blocs, réserve {} : {} fichiers, {after_creates} libres après les créations, \
             {filled} remplis, {left} libres ; suppression possible : {rm_ok}, troncature possible : {cut_ok}",
            w.w.committed().superblock().reserved_blocks,
            ids.len()
        );
        assert!(
            rm_ok + cut_ok > 0,
            "{blocks} blocs : plus rien ne libère de place, volume bloqué à jamais"
        );
        assert!(
            rm_ok > 0,
            "{blocks} blocs : aucune suppression ne passe (NoSpace) sur le volume plein"
        );
    }
}

/// Allocateur qui compte, fil par fil, les octets tenus et leur pic (le
/// même que `ardoise-fuzz/tests/allocation.rs`). La mémoire résidente du
/// processus ne mesure pas ce que tient un essai : elle mêle les essais
/// voisins qui tournent sur d'autres fils et ce que l'allocateur du système
/// garde après une libération. Lève `unsafe_code` : `GlobalAlloc` est un
/// trait `unsafe` ; il délègue à l'allocateur du système sans rien d'autre.
struct Counting;

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = CURRENT.try_with(|c| {
            let now = c.get() + layout.size();
            c.set(now);
            let _ = PEAK.try_with(|p| p.set(p.get().max(now)));
        });
        // SAFETY : délégation pure à l'allocateur du système.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = CURRENT.try_with(|c| c.set(c.get().saturating_sub(layout.size())));
        // SAFETY : délégation pure à l'allocateur du système.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// F. La borne de mémoire des modifications en attente (`max_pending`)
/// tient-elle quand on écrit dans un fichier validé puis qu'on le supprime
/// sans valider ? Le fichier supprimé compte zéro, mais garde ses tampons.
#[test]
fn pending_memory_stays_bounded_when_written_files_are_removed() {
    let opts = WriteOptions {
        allow_volatile: false,
        max_pending: 9 << 20,
    };
    let mut w = FsWriter::mount(empty(4096), opts).unwrap();
    let mut ids = Vec::new();
    for i in 0..100u32 {
        let name = format!("f{i}");
        let id = w
            .create(OBJ_ROOT, name.as_bytes(), ObjectKind::File, &mut budget())
            .unwrap();
        ids.push((id, name));
    }
    w.sync().unwrap();
    let chunk = vec![0x5Au8; 1 << 20];
    let before = CURRENT.with(Cell::get);
    PEAK.with(|p| p.set(before));
    let mut accepted = 0u64;
    for (id, name) in &ids {
        for k in 0..8u64 {
            w.write_at(*id, k << 20, &chunk, &mut budget()).unwrap();
            accepted += 1;
        }
        // Une neuvième écriture serait refusée : la borne est bien de 9 Mio.
        w.remove(OBJ_ROOT, name.as_bytes(), &mut budget()).unwrap();
    }
    // Pic, sur ce fil, de tout ce qu'ont tenu à la fois l'écrivain et
    // l'essai pendant les 800 écritures : sans borne, il dépasserait
    // 800 Mio.
    let held = PEAK.with(Cell::get).saturating_sub(before) >> 20;
    println!(
        "{accepted} Mio acceptés sans validation sous une borne de 9 Mio ; au plus {held} Mio tenus"
    );
    assert!(
        held < 16,
        "borne de 9 Mio, jusqu'à {held} Mio tenus en mémoire"
    );
}

/// A4. Le même volume plein, mais la table des domaines quitte son nœud
/// (25e domaine : 3 200 octets > 3 072) par la dernière validation qui
/// passe. Chaque changement d'usage coûte alors un bloc de plus qu'avant :
/// plus aucune suppression ni troncature ne tient dans ce qui reste.
#[test]
fn a_full_volume_whose_domain_table_leaves_its_node_is_not_stuck_forever() {
    let mut stuck = Vec::new();
    for blocks in [64u64, 256, 1024, 4096] {
        let mut w = World::new(empty(blocks));
        for i in 0..23u64 {
            w.w.create_domain(u64::MAX, 1, i + 1, DomainKind::Data)
                .unwrap();
        }
        assert!(try_sync(&mut w));
        assert_eq!(w.w.domains().len(), 24);
        let mut ids = Vec::new();
        loop {
            let name = format!("f{}", ids.len());
            match w.create(OBJ_ROOT, name.as_bytes(), false) {
                Ok(id) if try_sync(&mut w) => ids.push((id, name)),
                _ => {
                    let _ = w.w.discard();
                    w.m = w.committed.clone();
                    break;
                }
            }
        }
        for (id, _) in &ids {
            if !(w.write(*id, 0, &[7; 4096]).is_ok() && try_sync(&mut w)) {
                let _ = w.w.discard();
                w.m = w.committed.clone();
            }
        }
        let free = |w: &World<MemDevice>| {
            let sb = w.w.committed().superblock();
            sb.total_blocks - sb.used_blocks
        };
        let before = free(&w);
        // Le système installe une application de plus : 25e domaine.
        let made = w.w.create_domain(u64::MAX, 1, 99, DomainKind::Data).is_ok() && try_sync(&mut w);
        if !made {
            let _ = w.w.discard();
        }
        let left = free(&w);
        sound(&w.w.committed().device().clone());
        let mut freeing = 0u64;
        for (id, name) in &ids {
            w.w.remove(OBJ_ROOT, name.as_bytes(), &mut budget())
                .unwrap();
            let r = w.w.sync();
            w.w.discard().unwrap();
            if r.is_ok() {
                freeing += 1;
                break;
            }
            assert_eq!(r, Err(Error::NoSpace));
            w.w.truncate(*id, 0, &mut budget()).unwrap();
            let r = w.w.sync();
            w.w.discard().unwrap();
            if r.is_ok() {
                freeing += 1;
                break;
            }
            assert_eq!(r, Err(Error::NoSpace));
        }
        println!(
            "{blocks} blocs : {} fichiers, {before} libres, 25e domaine validé : {made}, {left} libres ; \
             opérations qui libèrent encore : {freeing}",
            ids.len()
        );
        if freeing == 0 {
            stuck.push(blocks);
        }
    }
    assert!(
        stuck.is_empty(),
        "volumes de {stuck:?} blocs : ni suppression ni troncature d'aucun fichier ne passe — bloqués à jamais"
    );
}

/// G. Image forgée, sommes justes : le superbloc annonce un « prochain
/// identifiant » déjà pris. L'écrivain s'en aperçoit-il avant d'écraser
/// l'objet qui porte cet identifiant ?
#[test]
fn a_forged_next_object_does_not_let_a_create_overwrite_a_live_object() {
    use ardoise_core::{CheckLimits, Filesystem, check};
    use ardoise_format::Superblock;
    let mut w = World::new(empty(128));
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    let x = w.create(d, b"x", false).unwrap();
    w.write(x, 0, &[0x42; 9000]).unwrap();
    assert!(try_sync(&mut w));
    let before = w.m.paths();
    let mut dev = w.w.into_device();
    let sb = *Filesystem::mount(&dev).unwrap().superblock();
    for mirror in [false, true] {
        let forged = Superblock {
            mirror,
            next_object: d,
            ..sb
        };
        *dev.block_mut(forged.location()).unwrap() = forged.encode().unwrap();
    }
    let fs = Filesystem::mount(&dev).unwrap();
    let verdict = check(&fs, &CheckLimits::default());
    println!(
        "check sur l'image forgée : {} erreur(s) {:?}",
        verdict.errors.len(),
        verdict.errors.first()
    );
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    let made = w.create(OBJ_ROOT, b"neuf", ObjectKind::File, &mut budget());
    let synced = w.sync().map(drop);
    println!(
        "création : {made:?} ; validation : {synced:?} ; lecture seule : {}",
        w.read_only()
    );
    let dev = w.into_device();
    let fs = Filesystem::mount(&dev).unwrap();
    let after = check(&fs, &CheckLimits::default());
    println!(
        "check après écriture : {} erreur(s) {:?}",
        after.errors.len(),
        after.errors.first()
    );
    let lost = fs.read_at(x, 0, &mut [0u8; 16], &mut budget());
    let dir = fs.list(d, None, 10, &mut budget()).map(|l| l.len());
    println!("d/x relu : {lost:?} ; liste de d : {dir:?}");
    assert!(
        made.is_err() || synced.is_err(),
        "l'écrivain a créé un objet sous l'identifiant {d} du dossier « d » et validé ; avant : {} chemins",
        before.len()
    );
}

/// Remplit `w` par le domaine système jusqu'au refus, une validation après
/// chaque opération (ou toutes les `batch`), selon `style` : 0, fichiers
/// vides ; 1, fichiers d'un bloc ; 2, noms longs (le dossier grandit) ;
/// 3, mélange, avec des domaines créés en route. Rend les noms validés.
fn fill(
    w: &mut World<MemDevice>,
    tag: &str,
    style: u64,
    batch: u64,
    rng: &mut Rng,
) -> Vec<Vec<u8>> {
    let mut names = Vec::new();
    let mut pending = Vec::new();
    let mut refusals = 0;
    for n in 0u64.. {
        let kind = if style == 3 { rng.below(4) } else { style };
        let name = match kind {
            2 => format!("{tag}{n:0>200}").into_bytes(),
            _ => format!("{tag}{n}").into_bytes(),
        };
        if kind == 3 {
            // Un domaine de plus : la table grossit, le plancher aussi.
            let _ = w.w.create_domain(1 << 40, n + 1, 1, DomainKind::Data);
        }
        let size = match kind {
            1 => 4096,
            3 => rng.below(9) as usize * 3000,
            _ => 0,
        };
        // Un fichier créé dont l'écriture est refusée existe, vide.
        let done = w.create(OBJ_ROOT, &name, false).and_then(|f| {
            pending.push(name);
            if size == 0 {
                Ok(())
            } else {
                w.write(f, 0, &vec![n as u8 | 1; size])
            }
        });
        let mut ok = match done {
            Ok(()) => true,
            Err(Error::NoSpace) => false,
            Err(e) => panic!("{e:?}"),
        };
        if !ok || pending.len() as u64 >= batch {
            // Ce qui attend se valide ou s'abandonne en entier ; une
            // validation refusée est un refus comme un autre.
            if try_sync(w) {
                names.append(&mut pending);
            } else {
                pending.clear();
                ok = false;
            }
        }
        if !ok {
            refusals += 1;
            // Le mélange insiste : une opération plus petite peut passer.
            if style != 3 || refusals > 40 {
                break;
            }
        }
    }
    names
}

/// La promesse de la réserve (conception, 5.11) : sur un volume rempli
/// jusqu'au refus par le domaine système — celui de la racine, donc de tout
/// ce que l'outil écrit —, **chaque** libération passe, seule, une par une,
/// jusqu'au volume vide : troncature à zéro puis suppression de chaque
/// fichier. La table des objets gagne un niveau en route (127e objet), la
/// table des domaines sort de son nœud (25e domaine), le dossier racine
/// prend des nœuds internes (noms longs).
#[test]
fn a_volume_filled_to_the_brim_releases_everything_one_operation_at_a_time() {
    let mut fullest = u64::MAX;
    for blocks in [64u64, 100, 256, 1024] {
        for style in 0..4u64 {
            let mut w = World::new(empty(blocks));
            let mut rng = Rng(blocks * 31 + style + 1);
            let mut names = fill(&mut w, "f", style, 1, &mut rng);
            let sb = *w.w.committed().superblock();
            let free = sb.total_blocks - sb.used_blocks;
            fullest = fullest.min(free);
            assert!(!names.is_empty() && free < 600, "{blocks}/{style} : {free}");
            sound(w.w.committed().device());
            // Dans un ordre quelconque.
            for i in (1..names.len()).rev() {
                names.swap(i, rng.below(i as u64 + 1) as usize);
            }
            for (i, name) in names.iter().enumerate() {
                let what = format!("{blocks} blocs, style {style}, fichier {i}");
                if i % 2 == 0 {
                    let (f, _) = w.w.lookup(OBJ_ROOT, name, &mut budget()).unwrap();
                    w.truncate(f, 0)
                        .unwrap_or_else(|e| panic!("{what} : {e:?}"));
                    w.w.sync().unwrap_or_else(|e| panic!("{what} : {e:?}"));
                    w.committed = w.m.clone();
                }
                w.remove(OBJ_ROOT, name)
                    .unwrap_or_else(|e| panic!("{what} : {e:?}"));
                w.w.sync().unwrap_or_else(|e| panic!("{what} : {e:?}"));
                w.committed = w.m.clone();
            }
            w.same();
            assert!(sound(w.w.committed().device()).is_empty());
        }
    }
    // Le plancher n'est pas un matelas : le plus plein des volumes n'a
    // gardé qu'une poignée de blocs.
    assert!(fullest <= 12, "{fullest}");
}

/// La même promesse quand la table des objets gagne son troisième niveau
/// (16 130e identifiant) juste avant le refus.
#[test]
fn a_full_volume_with_a_three_level_object_table_still_releases() {
    let mut w = World::new(empty(17_200));
    let mut rng = Rng(5);
    let names = fill(&mut w, "f", 0, 64, &mut rng);
    assert!(w.w.committed().superblock().next_object > 127 * 127 + 1);
    assert_eq!(w.w.committed().superblock().object_table.level, 2);
    // Jusqu'au bord, une opération à la fois.
    let mut last = fill(&mut w, "g", 0, 1, &mut rng);
    last.extend(names.into_iter().take(200));
    for name in &last {
        w.remove(OBJ_ROOT, name).unwrap();
        w.w.sync().unwrap();
        w.committed = w.m.clone();
    }
    w.same();
    sound(w.w.committed().device());
}

/// Raccourcir un fichier sans le vider ouvre la réserve, pas le plancher.
/// Sur un volume rempli par le domaine système, la troncature qui réécrit
/// un bloc est refusée, celle qui vide passe ; au bord de la réserve, dans
/// le domaine d'un utilisateur, la première passe encore.
#[test]
fn shrinking_a_file_opens_the_reserve_but_not_the_floor() {
    let cut = 15 * 4096 + 100;
    let mut w = World::new(empty(256));
    let big = w.create(OBJ_ROOT, b"gros", false).unwrap();
    w.write(big, 0, &[5u8; 16 * 4096]).unwrap();
    w.sync();
    fill(&mut w, "f", 1, 1, &mut Rng(9));
    assert_eq!(w.write(big, 0, &[6u8; 4096]), Err(Error::NoSpace));
    assert_eq!(w.truncate(big, cut), Err(Error::NoSpace));
    w.truncate(big, 0).unwrap();
    assert!(try_sync(&mut w));
    assert!(w.floored && w.above_floor());

    let mut w = World::new(empty(256));
    let dom = w.w.create_domain(u64::MAX, 1, 1, DomainKind::User).unwrap();
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    w.set_domain(d, dom).unwrap();
    let big = w.create(d, b"gros", false).unwrap();
    w.write(big, 0, &[5u8; 16 * 4096]).unwrap();
    w.sync();
    for n in 0u64.. {
        let f = w.create(d, format!("f{n}").as_bytes(), false);
        if f.is_err() || w.write(f.unwrap(), 0, &[7; 4096]).is_err() {
            break;
        }
        w.sync();
    }
    w.sync();
    let sb = *w.w.committed().superblock();
    let free = sb.total_blocks - sb.used_blocks;
    assert!(free >= sb.reserved_blocks && free < sb.reserved_blocks + 8);
    assert_eq!(w.write(big, 0, &[6u8; 4096]), Err(Error::NoSpace));
    w.truncate(big, cut).unwrap();
    assert!(try_sync(&mut w));
    assert_eq!(w.w.stat(big, &mut budget()).unwrap().size, cut);
}

/// Un volume construit au plus juste est fait pour être lu : monté en
/// écriture, il refuse ce qui demande de la place, ne garantit pas ses
/// suppressions (son plancher n'a jamais été libre, le rapport de
/// construction le dit), et rien n'y casse.
#[test]
fn a_volume_built_full_is_made_to_be_read() {
    let mut tree = Dir::new();
    for i in 0..6u8 {
        let content = vec![i + 1; 40_000 + 4096 * usize::from(i)];
        tree.entries
            .insert(vec![b'f', b'0' + i], Entry::File(content));
    }
    let options = |total| BuildOptions {
        total_blocks: total,
        uuid: [7; 16],
        time: 1_765_000_000_000_000_000,
        reserved_blocks: None,
    };
    let (dev, report) = (64..256u64)
        .find_map(|total| {
            let mut dev = MemDevice::new(total);
            let report = build(&mut dev, &tree, &options(total)).ok()?;
            Some((dev, report))
        })
        .unwrap();
    assert_eq!(report.used_blocks, dev.block_count());
    assert!(report.floor_blocks >= 7, "{report:?}");
    let before = sound(&dev);
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    assert_eq!(w.floor_blocks(), report.floor_blocks);
    assert_eq!(
        w.create(OBJ_ROOT, b"g", ObjectKind::File, &mut budget()),
        Err(Error::NoSpace)
    );
    // Sans un bloc libre, même une suppression ne peut pas se valider.
    let removed = w
        .remove(OBJ_ROOT, b"f0", &mut budget())
        .and_then(|()| w.sync().map(drop));
    assert_eq!(removed, Err(Error::NoSpace));
    w.discard().unwrap();
    assert!(!w.read_only());
    assert_eq!(sound(w.committed().device()), before);
}

/// La table des domaines s'écrit en étendues d'un bloc : changer l'usage
/// d'un domaine réécrit son bloc et celui du domaine système, pas leurs
/// granules de 16 blocs, et aucune fragmentation ne peut changer la forme
/// de la table entre l'opération et la validation. C'est ce que le
/// plancher compte : avec 6 400 domaines (200 blocs de table), une
/// suppression écrit 12 blocs — le dossier, la table des objets, deux
/// blocs de carte, six pour la table des domaines (deux blocs, trois nœuds
/// d'arbre, son nœud), les deux superblocs — et non 42.
#[test]
fn a_large_domain_table_is_rewritten_block_by_block() {
    let mut w = World::new(empty(2048));
    for i in 1..6400u64 {
        w.w.create_domain(u64::MAX, 1, i, DomainKind::Data).unwrap();
    }
    w.w.sync().unwrap();
    let spots: Vec<u64> = (0..12u32)
        .map(|g| {
            let d = w
                .create(OBJ_ROOT, format!("d{g}").as_bytes(), true)
                .unwrap();
            w.set_domain(d, 100 + 512 * g).unwrap();
            w.create(d, b"f", false).unwrap();
            d
        })
        .collect();
    w.sync();
    for d in spots {
        w.remove(d, b"f").unwrap();
        let report = w.w.sync().unwrap();
        w.committed = w.m.clone();
        assert_eq!(report.blocks_written, 12, "dossier {d}");
        assert!(report.blocks_written <= w.w.floor_blocks() + 2);
    }
    w.same();
    sound(w.w.committed().device());
}

/// I1, de près : supprimer un fichier validé rend la mémoire de ce qui
/// attendait pour lui, et le compteur le dit. Ses anciennes étendues, déjà
/// remplacées par des écritures en attente, ne sont libérées qu'une fois.
#[test]
fn removing_a_file_gives_back_the_memory_of_its_pending_writes() {
    let mut w = World::new(empty(1024));
    let f = w.create(OBJ_ROOT, b"f", false).unwrap();
    w.write(f, 0, &[1u8; 40 * 4096]).unwrap();
    w.sync();
    let used = w.w.committed().superblock().used_blocks;
    assert_eq!(w.w.pending_memory(), 0);
    w.write(f, 8 * 4096, &[2u8; 20 * 4096]).unwrap();
    w.truncate(f, 30 * 4096 + 5).unwrap();
    assert!(w.w.pending_memory() > 20 * 4096);
    w.remove(OBJ_ROOT, b"f").unwrap();
    // Deux objets touchés (le fichier, son dossier) et une feuille.
    assert!(w.w.pending_memory() < 2048, "{}", w.w.pending_memory());
    w.sync();
    // Le fichier (41 blocs) et la feuille du dossier, vide désormais.
    assert_eq!(w.w.committed().superblock().used_blocks, used - 42);
    assert_eq!(w.w.pending_memory(), 0);
}

/// Le mutant survivant de la relecture n° 2 : sans la garde des
/// identifiants réservés, `truncate`, `write_at` ou un lot atteindraient la
/// table des domaines (objet 1) par l'interface publique.
#[test]
fn reserved_objects_cannot_be_written_or_truncated() {
    let mut w = World::new(empty(128));
    w.quota(40);
    w.sync();
    let before = w.w.domains().to_vec();
    for id in [0u64, 1, 3, 15] {
        let b = &mut budget();
        assert_eq!(w.w.truncate(id, 0, b), Err(Error::NotFound), "{id}");
        assert_eq!(w.w.truncate(id, 1 << 20, b), Err(Error::NotFound), "{id}");
        assert_eq!(w.w.write_at(id, 0, b"x", b), Err(Error::NotFound), "{id}");
        assert_eq!(w.w.write_at(id, 0, b"", b), Err(Error::NotFound), "{id}");
        let lot = [Op::Truncate { id, size: 0 }];
        assert_eq!(w.w.apply(&lot, b), Err(Error::NotFound), "{id}");
    }
    assert!(!w.w.pending());
    w.sync();
    assert_eq!(w.w.domains(), before);
}

/// M2 : un fichier dont l'arbre d'étendues est abîmé. Sa suppression est
/// refusée à l'opération, sous le budget de l'appelant ; avant, elle
/// répondait `Ok`, et c'est la validation qui tombait, volume en lecture
/// seule, en emportant ce qu'attendaient les autres programmes.
#[test]
fn removing_a_file_whose_tree_is_damaged_is_refused_at_once() {
    let mut w = World::new(empty(2048));
    let f = w.create(OBJ_ROOT, b"gros", false).unwrap();
    for g in 0..100u64 {
        w.write(f, g * 65_536, &[g as u8 + 1; 65_536]).unwrap();
    }
    let other = w.create(OBJ_ROOT, b"autre", false).unwrap();
    w.sync();
    let healthy = w.w.into_device();
    // Le budget de l'appelant borne ce que la suppression fait lire, arbre
    // compris : un bloc de moins, et elle est refusée.
    let mut spent = Budget::new(1 << 20);
    let mut w = FsWriter::mount(healthy.clone(), WriteOptions::default()).unwrap();
    w.remove(OBJ_ROOT, b"gros", &mut spent).unwrap();
    w.sync().unwrap();
    let mut w = FsWriter::mount(healthy.clone(), WriteOptions::default()).unwrap();
    let short = &mut Budget::new(spent.used() - 1);
    assert_eq!(w.remove(OBJ_ROOT, b"gros", short), Err(Error::WorkLimit));
    assert!(!w.pending());
    // La racine de l'arbre d'étendues, abîmée d'un bit.
    let mut dev = healthy;
    let root = {
        let fs = Filesystem::mount(&dev).unwrap();
        let p = fs.node_pointer(f, &mut budget()).unwrap();
        match ObjectNode::decode(dev.block(p.block).unwrap())
            .unwrap()
            .content
        {
            NodeContent::ExtentTree(root) => root.block,
            content => panic!("{content:?}"),
        }
    };
    let mut b = *dev.block(root).unwrap();
    b[100] ^= 1;
    dev.write_block(root, &b).unwrap();
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.write_at(other, 0, b"le travail d'un autre", &mut budget())
        .unwrap();
    let refused = w.remove(OBJ_ROOT, b"gros", &mut budget());
    assert!(
        matches!(refused, Err(Error::Corrupted { .. })),
        "{refused:?}"
    );
    w.sync().unwrap();
    assert!(!w.read_only());
    let mut back = [0u8; 21];
    w.committed()
        .read_at(other, 0, &mut back, &mut budget())
        .unwrap();
    assert_eq!(&back, b"le travail d'un autre");
}

/// Un dossier ne grandit pas au-delà de max(1, réserve / 8) nœuds internes :
/// c'est ce qui borne le coût de ses suppressions. Avec une réserve de 8
/// blocs, un seul nœud interne ; des noms de 250 octets le remplissent en
/// quelques centaines d'entrées, et la suivante est refusée alors que le
/// volume est presque vide. Ailleurs on crée encore, et tout se supprime.
#[test]
fn a_directory_stops_growing_where_the_floor_stops_covering_it() {
    let mut dev = MemDevice::new(4096);
    let opts = BuildOptions {
        total_blocks: 4096,
        uuid: [3; 16],
        time: 1_765_000_000_000_000_000,
        reserved_blocks: Some(8),
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    let mut w = World::new(dev);
    let mut names = Vec::new();
    let refused = loop {
        let name = format!("{:0>250}", names.len()).into_bytes();
        match w.create(OBJ_ROOT, &name, false) {
            Ok(_) => names.push(name),
            Err(e) => break e,
        }
        if names.len() % 16 == 0 {
            w.sync();
        }
    };
    w.sync();
    assert_eq!(refused, Error::NoSpace);
    assert!((100..600).contains(&names.len()), "{}", names.len());
    let sb = *w.w.committed().superblock();
    assert!(sb.total_blocks - sb.used_blocks > 3000);
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    w.create(d, b"f", false).unwrap();
    w.sync();
    for name in &names {
        w.remove(OBJ_ROOT, name).unwrap();
        assert!(try_sync(&mut w));
    }
    w.same();
}

/// I4 : le banc juge les refus. Opérations aléatoires sous une borne de
/// mémoire de 192 Kio et un quota serré, sur des volumes de 96 à 2 048 blocs : chaque
/// `NoSpace`, `QuotaExceeded` ou `PendingLimit` doit être justifié par une
/// ressource qui pouvait manquer, chaque déplacement de dossier entre
/// domaines est refusé comme le modèle le dit, la mémoire comptée reste
/// entre ce qui est tenu au moins et le plafond, et après chaque validation
/// une suppression et une troncature à zéro passent sur une copie.
#[test]
fn refusals_are_judged_by_the_model() {
    let (mut refused, mut limits) = (0u64, 0u64);
    for seed in 1..=12u64 {
        let opts = WriteOptions {
            max_pending: 192 << 10,
            ..WriteOptions::default()
        };
        let blocks = [96u64, 400, 2048][(seed % 3) as usize];
        let mut w = World::with_options(empty(blocks), opts);
        if seed % 2 == 0 {
            w.quota(20 + seed);
        }
        w.sync();
        let mut rng = Rng(seed * 7919);
        for step in 0..400u64 {
            w.random(&mut rng);
            if step % 9 == 8 {
                w.sync();
            }
        }
        w.sync();
        refused += w.refused;
        limits += w.limited;
    }
    // Le banc a bien rencontré des refus, dont des refus de mémoire.
    assert!(refused > 300 && limits > 5, "{refused} refus, {limits}");
}
