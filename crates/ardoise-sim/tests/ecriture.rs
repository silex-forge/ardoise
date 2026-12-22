//! Écriture par copie sur écriture : le cœur contre le modèle de référence.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Error, Filesystem, FsWriter, IoError, MemDevice, Op,
    SCRUB_STEP_BLOCKS, ScrubCursor, WriteOptions,
};
use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, DomainKind, FormatError, OBJ_ROOT, ObjectKind, Superblock,
    radix_entry,
};
use ardoise_sim::SimDisk;
use ardoise_sim::model::{Item, paths_of};
use common::{Rng, World, budget, empty, sound, tangled};

fn world(blocks: u64) -> World<SimDisk> {
    World::new(SimDisk::new(empty(blocks)))
}

#[test]
fn random_operations_agree_with_the_model() {
    let mut refused = 0;
    for seed in 1..=24u64 {
        let mut w = world(2048);
        let mut quota = false;
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        // Une graine sur deux : un domaine limité à 40 blocs.
        if seed % 2 == 0 {
            w.quota(40);
            quota = true;
        }
        for _ in 0..250 {
            w.random(&mut rng);
            w.same();
            if rng.below(8) == 0 {
                w.sync();
            }
        }
        w.sync();
        // Un second montage relit tout de la même façon.
        let dev = w.w.into_device().current();
        assert_eq!(sound(&dev), w.m.paths());
        // Le quota a été rencontré (sur 8 Mio, rien d'autre ne refuse).
        assert!(quota || w.refused == 0, "graine {seed}");
        refused += w.refused;
    }
    assert!(refused > 100, "{refused}");
}

#[test]
fn a_full_volume_still_agrees_with_the_model() {
    for seed in 1..=6u64 {
        let mut w = world(96);
        let mut rng = Rng(seed);
        for _ in 0..300 {
            w.random(&mut rng);
            w.same();
            if rng.below(4) == 0 {
                w.sync();
            }
        }
        w.sync();
        assert!(w.refused > 0);
    }
}

#[test]
fn holes_read_as_zeros_and_a_shrunk_file_leaks_nothing_when_it_grows() {
    let mut w = world(256);
    let f = w.create(OBJ_ROOT, b"f", false).unwrap();
    w.write(f, 0, &[0xAA; 9000]).unwrap();
    w.sync();
    // La coupe traverse le deuxième bloc : ce qui suit l'octet 5 000 doit
    // disparaître du bloc gardé.
    w.truncate(f, 5000).unwrap();
    w.sync();
    w.truncate(f, 9000).unwrap();
    w.same();
    w.sync();
    let mut out = vec![0xFFu8; 9000];
    assert_eq!(w.w.read_at(f, 0, &mut out, &mut budget()), Ok(9000));
    assert!(out[..5000].iter().all(|b| *b == 0xAA));
    assert!(out[5000..].iter().all(|b| *b == 0));
    // Même chose sans validation entre les deux, et pour un trou jamais
    // écrit, loin après la fin.
    w.truncate(f, 100).unwrap();
    w.write(f, 300_000, b"fin").unwrap();
    w.same();
    w.sync();
    let st = w.w.stat(f, &mut budget()).unwrap();
    assert_eq!(st.size, 300_003);
    // Nœud, premier bloc, dernier bloc : le trou entre eux ne coûte rien.
    assert_eq!(st.blocks, 3);
}

#[test]
fn modification_times_follow_the_clock_without_invention() {
    let mut w = world(64);
    w.w.set_clock(50);
    let f =
        w.w.create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget())
            .unwrap();
    let t0 = w.w.stat(f, &mut budget()).unwrap().modified;
    // L'horloge recule (heure remise) : la modification la suit ; avant
    // 0.20.0, elle avançait d'une nanoseconde inventée.
    w.w.set_clock(10);
    w.w.write_at(f, 0, b"x", &mut budget()).unwrap();
    let t1 = w.w.stat(f, &mut budget()).unwrap().modified;
    w.w.write_at(f, 0, b"y", &mut budget()).unwrap();
    let t2 = w.w.stat(f, &mut budget()).unwrap().modified;
    assert_eq!((t0, t1, t2), (Some(50), Some(10), Some(10)));
    w.w.set_clock(1000);
    w.w.truncate(f, 0, &mut budget()).unwrap();
    assert_eq!(w.w.stat(f, &mut budget()).unwrap().modified, Some(1000));
}

#[test]
fn a_large_directory_splits_merges_and_grows_the_object_table() {
    let mut w = world(1024);
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    let name = |i: u32| format!("{:0>200}", i.wrapping_mul(2_654_435_761) % 100_000).into_bytes();
    for i in 0..400 {
        w.create(d, &name(i), i % 7 == 0).unwrap();
        if i % 97 == 0 {
            w.sync();
        }
    }
    w.same();
    w.sync();
    // 400 noms de 200 octets : plusieurs niveaux internes ; 400 objets :
    // une table des objets de hauteur 2.
    let sb = *w.w.committed().superblock();
    assert_eq!(sb.object_table.level, 1);
    let blocks = w.w.stat(d, &mut budget()).unwrap().blocks;
    assert!(blocks > 22, "{blocks}");
    for i in 0..400 {
        if i % 5 != 0 {
            w.remove(d, &name(i)).unwrap();
        }
        if i % 89 == 0 {
            w.sync();
        }
    }
    w.same();
    w.sync();
    // Les feuilles vidées se regroupent : 80 noms tiennent dans 5 feuilles.
    let after = w.w.stat(d, &mut budget()).unwrap().blocks;
    assert!(after <= 10, "{after}");
}

#[test]
fn a_file_of_more_than_96_extents_uses_a_tree_and_stays_editable() {
    let mut w = world(4096);
    let f = w.create(OBJ_ROOT, b"gros", false).unwrap();
    let mut rng = Rng(3);
    // 100 granules de 64 Kio.
    for g in 0..100u64 {
        w.write(f, g * 65_536, &rng.bytes(65_536)).unwrap();
        if g % 30 == 0 {
            w.sync();
        }
    }
    w.sync();
    // 1 600 blocs de données, le nœud, une feuille d'arbre.
    assert_eq!(w.w.stat(f, &mut budget()).unwrap().blocks, 1602);
    w.write(f, 3_000_000, &rng.bytes(200_000)).unwrap();
    w.same();
    w.sync();
    w.truncate(f, 96 * 65_536).unwrap();
    w.sync();
    // 96 étendues : de retour dans le nœud.
    assert_eq!(w.w.stat(f, &mut budget()).unwrap().blocks, 1537);
    w.remove(OBJ_ROOT, b"gros").unwrap();
    w.sync();
    assert_eq!(w.w.committed().superblock().used_blocks, 9);
}

#[test]
fn quotas_are_exact_and_a_refusal_has_no_effect() {
    let mut w = world(512);
    let dom = w.w.create_domain(20, 7, 9, DomainKind::Data).unwrap();
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    w.set_domain(d, dom).unwrap();
    let usage = |w: &World<SimDisk>| w.w.domains()[dom as usize].usage;
    assert_eq!(usage(&w), 1);
    // Un fichier vide coûte son nœud, et la première feuille du dossier.
    let f = w.create(d, b"f", false).unwrap();
    assert_eq!(usage(&w), 3);
    w.write(f, 0, &[1; 40_000]).unwrap();
    assert_eq!(usage(&w), 13);
    w.sync();
    // 7 blocs restent : 8 blocs de plus sont refusés, sans effet.
    assert_eq!(
        w.write(f, 40_960, &[2; 8 * 4096]),
        Err(Error::QuotaExceeded)
    );
    assert_eq!(usage(&w), 13);
    w.same();
    w.write(f, 40_960, &[2; 6 * 4096]).unwrap();
    assert_eq!(usage(&w), 19);
    // Les métadonnées comptent : plus qu'un bloc, un fichier vide passe,
    // le suivant non.
    w.create(d, b"g", false).unwrap();
    assert_eq!(w.create(d, b"h", false), Err(Error::QuotaExceeded));
    assert_eq!(usage(&w), 20);
    w.same();
    w.sync();
    // Un fichier qui entre dans le domaine y est recompté d'un bloc.
    let out = w.create(OBJ_ROOT, b"dehors", false).unwrap();
    w.write(out, 0, &[3; 5000]).unwrap();
    let to = (d, b"dedans".as_slice());
    assert_eq!(
        w.rename((OBJ_ROOT, b"dehors"), to, false),
        Err(Error::QuotaExceeded)
    );
    w.same();
    // Une suppression passe toujours, et rend ses blocs.
    w.remove(d, b"f").unwrap();
    assert_eq!(usage(&w), 3);
    w.rename((OBJ_ROOT, b"dehors"), to, false).unwrap();
    assert_eq!(usage(&w), 6);
    assert_eq!(w.w.stat(out, &mut budget()).unwrap().domain, dom);
    // Un dossier ne change pas de domaine.
    let sub = w.create(OBJ_ROOT, b"sub", true).unwrap();
    assert_eq!(
        w.w.rename((OBJ_ROOT, b"sub"), (d, b"sub"), false, &mut budget()),
        Err(Error::CrossDomain)
    );
    assert_eq!(w.set_domain(d, 0), Err(Error::NotEmpty));
    assert_eq!(w.set_domain(sub, 9), Err(Error::UnknownDomain));
    assert_eq!(w.w.set_limit(dom, 5), Err(Error::QuotaExceeded));
    assert_eq!(w.w.set_limit(0, 5), Err(Error::UnknownDomain));
    w.w.set_limit(dom, 6).unwrap();
    assert_eq!(w.write(out, 0, &[4; 9000]), Err(Error::QuotaExceeded));
    w.same();
    w.sync();
    let again = FsWriter::mount(w.w.into_device().current(), WriteOptions::default()).unwrap();
    let got = again.domains()[dom as usize];
    assert_eq!(
        (got.limit, got.usage, got.user, got.application),
        (6, 6, 7, 9)
    );
}

/// 0.18.0 : un domaine compte ses objets, fichiers et dossiers, et les
/// limite ; le compte suit créations, suppressions, déplacements entre
/// domaines, et survit au remontage. Le domaine système ne compte rien.
#[test]
fn objects_are_counted_and_limited_per_domain() {
    let mut w = world(512);
    let dom = w.w.create_domain(u64::MAX, 7, 9, DomainKind::Data).unwrap();
    assert_eq!(w.w.domains()[dom as usize].objects_limit, u64::MAX);
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    w.set_domain(d, dom).unwrap();
    let objects = |w: &World<SimDisk>| w.w.domains()[dom as usize].objects;
    assert_eq!(objects(&w), 1);
    w.w.set_object_limit(dom, 3).unwrap();
    w.create(d, b"f", false).unwrap();
    let sub = w.create(d, b"sub", true).unwrap();
    assert_eq!(objects(&w), 3);
    w.same();
    // Un objet de plus : refusé, sans effet, fichier comme dossier.
    assert_eq!(w.create(d, b"g", false), Err(Error::QuotaExceeded));
    assert_eq!(w.create(sub, b"h", true), Err(Error::QuotaExceeded));
    assert_eq!(objects(&w), 3);
    w.same();
    // Un fichier qui entre dans le domaine y compte ; refusé au-delà.
    w.create(OBJ_ROOT, b"dehors", false).unwrap();
    assert_eq!(
        w.rename((OBJ_ROOT, b"dehors"), (d, b"dedans"), false),
        Err(Error::QuotaExceeded)
    );
    w.same();
    // Supprimer rend sa place ; renommer dans le domaine ne change rien.
    w.remove(d, b"f").unwrap();
    assert_eq!(objects(&w), 2);
    w.rename((OBJ_ROOT, b"dehors"), (d, b"dedans"), false)
        .unwrap();
    assert_eq!(objects(&w), 3);
    w.rename((d, b"dedans"), (sub, b"ici"), false).unwrap();
    assert_eq!(objects(&w), 3);
    // Sortir un fichier du domaine le décompte.
    w.rename((sub, b"ici"), (OBJ_ROOT, b"revenu"), false)
        .unwrap();
    assert_eq!(objects(&w), 2);
    // Remplacer par renommage : la cible retirée est décomptée.
    w.create(d, b"a", false).unwrap();
    w.rename((d, b"a"), (OBJ_ROOT, b"revenu"), true).unwrap();
    assert_eq!(objects(&w), 2);
    w.same();
    // Né puis supprimé avant toute validation : rien ne reste compté.
    w.create(d, b"bref", false).unwrap();
    w.remove(d, b"bref").unwrap();
    assert_eq!(objects(&w), 2);
    assert_eq!(w.w.set_object_limit(dom, 1), Err(Error::QuotaExceeded));
    assert_eq!(w.w.set_object_limit(0, 5), Err(Error::UnknownDomain));
    w.same();
    w.sync();
    let again = FsWriter::mount(w.w.into_device().current(), WriteOptions::default()).unwrap();
    let got = again.domains()[dom as usize];
    assert_eq!((got.objects, got.objects_limit), (2, 3));
    assert_eq!(
        (again.domains()[0].objects, again.domains()[0].objects_limit),
        (0, 0)
    );
    assert_ne!(
        again.committed().superblock().ro_compat & ardoise_format::RO_COMPAT_OBJECT_COUNTS,
        0
    );
}

/// 0.18.0 : `move_to_domain` range un dossier plein sans toucher à ce
/// qu'il contient ; reprendre un arbre se fait des feuilles vers la racine,
/// et les comptes sont justes après chaque pas.
#[test]
fn a_filled_tree_moves_to_a_domain_object_by_object() {
    let mut w = world(512);
    let dom = w.w.create_domain(u64::MAX, 1, 1, DomainKind::User).unwrap();
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    let sub = w.create(d, b"sub", true).unwrap();
    let f = w.create(sub, b"f", false).unwrap();
    w.write(f, 0, &[9; 9000]).unwrap();
    w.sync();
    let blocks = |w: &World<SimDisk>| w.w.domains()[dom as usize].usage;
    assert_eq!(w.set_domain(d, dom), Err(Error::NotEmpty));
    for id in [f, sub, d] {
        w.move_to_domain(id, dom).unwrap();
        w.same();
    }
    // Le nœud de f et ses 3 blocs, deux dossiers d'un nœud et d'une feuille.
    assert_eq!(blocks(&w), 4 + 2 + 2);
    assert_eq!(w.w.domains()[dom as usize].objects, 3);
    // Déjà rangé : rien n'est récrit.
    w.sync();
    w.move_to_domain(d, dom).unwrap();
    assert!(!w.w.pending());
    assert_eq!(w.move_to_domain(OBJ_ROOT, dom), Err(Error::NotFound));
    assert_eq!(w.move_to_domain(d, 9), Err(Error::UnknownDomain));
    w.sync();
    let dev = w.w.into_device().current();
    let fs = Filesystem::mount(&dev).unwrap();
    let report = ardoise_core::check(&fs, &ardoise_core::CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// 0.18.0 : la place d'un domaine gardé. Un autre domaine remplit le
/// volume : il s'arrête avant elle, et le domaine gardé écrit encore jusqu'à
/// sa limite, et récrit tout ce qu'il tient, validation après validation.
#[test]
fn a_guarded_domain_keeps_its_room_when_another_fills_the_volume() {
    let mut w = world(512);
    let greedy = w.w.create_domain(u64::MAX, 1, 1, DomainKind::User).unwrap();
    let kept = w.w.create_domain(24, 1, 2, DomainKind::Config).unwrap();
    let g = w.create(OBJ_ROOT, b"g", true).unwrap();
    w.set_domain(g, greedy).unwrap();
    let k = w.create(OBJ_ROOT, b"k", true).unwrap();
    w.set_domain(k, kept).unwrap();
    assert_eq!(w.w.guard(0), Err(Error::UnknownDomain));
    assert_eq!(w.w.guard(3), Err(Error::UnknownDomain));
    w.w.guard(kept).unwrap();
    assert_eq!(w.w.guarded_blocks(greedy), 48);
    assert_eq!(w.w.guarded_blocks(kept), 0);
    assert_eq!(w.w.guarded_blocks(0), 0);
    w.sync();
    let mut n = 0u64;
    loop {
        let f = w.create(g, format!("f{n}").as_bytes(), false);
        if f.is_err() || w.write(f.unwrap(), 0, &[7; 4 * 4096]).is_err() {
            break;
        }
        n += 1;
        w.sync();
    }
    w.sync();
    let sb = *w.w.committed().superblock();
    let free = sb.total_blocks - sb.used_blocks;
    assert!(free >= sb.reserved_blocks + 48, "{free}");
    // Le domaine gardé : jusqu'à sa limite, puis tout récrit, trois fois.
    let f = w.create(k, b"etat", false).unwrap();
    w.write(f, 0, &[1; 20 * 4096]).unwrap();
    w.sync();
    for round in 0..3u8 {
        w.write(f, 0, &[round; 20 * 4096]).unwrap();
        w.sync();
    }
    assert_eq!(
        w.write(f, 20 * 4096, &[5; 8 * 4096]),
        Err(Error::QuotaExceeded)
    );
    w.same();
    // Sans garde, le même remplissage ne laisse que la réserve.
    let mut w = world(512);
    let greedy = w.w.create_domain(u64::MAX, 1, 1, DomainKind::User).unwrap();
    let g = w.create(OBJ_ROOT, b"g", true).unwrap();
    w.set_domain(g, greedy).unwrap();
    w.sync();
    let mut n = 0u64;
    loop {
        let f = w.create(g, format!("f{n}").as_bytes(), false);
        if f.is_err() || w.write(f.unwrap(), 0, &[7; 4 * 4096]).is_err() {
            break;
        }
        n += 1;
        w.sync();
    }
    w.sync();
    let sb = *w.w.committed().superblock();
    assert!(sb.total_blocks - sb.used_blocks < sb.reserved_blocks + 24);
}

/// 0.18.0 : un volume d'avant, qui ne dit pas compter les objets de ses
/// domaines, s'écrit s'il n'a que le domaine système (ses comptes sont
/// justes) et le dit à la validation ; avec d'autres domaines, il se lit
/// et ne s'écrit pas.
#[test]
fn a_volume_from_before_counts_only_if_its_counts_are_right() {
    // `empty` construit un volume sans le bit, comme 0.17.0.
    let dev = empty(256);
    assert_eq!(Filesystem::mount(&dev).unwrap().superblock().ro_compat, 0);
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    assert!(!w.read_only());
    let dom = w.create_domain(10, 1, 1, DomainKind::Data).unwrap();
    w.sync().unwrap();
    assert_eq!(
        w.committed().superblock().ro_compat,
        ardoise_format::RO_COMPAT_OBJECT_COUNTS
    );
    assert_eq!(dom, 1);
    // Le même, le bit effacé : des domaines dont les objets ne sont pas
    // comptés.
    let mut dev = w.into_device();
    let sb = *Filesystem::mount(&dev).unwrap().superblock();
    for location in [sb.location(), Superblock { mirror: true, ..sb }.location()] {
        let block = Superblock {
            ro_compat: 0,
            mirror: location != sb.location(),
            ..sb
        }
        .encode()
        .unwrap();
        dev.write_block(location, &block).unwrap();
    }
    let again = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    assert!(again.read_only());
    assert_eq!(again.domains().len(), 2);
}

#[test]
fn many_domains_spill_the_table_out_of_its_node() {
    let mut w = world(256);
    for i in 0..40 {
        assert_eq!(
            w.w.create_domain(100, i, 1, DomainKind::Cache),
            Ok(i as u32 + 1)
        );
    }
    assert_eq!(
        w.w.create_domain(1, 0, 0, DomainKind::System),
        Err(Error::UnknownDomain)
    );
    w.sync();
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    w.set_domain(d, 33).unwrap();
    w.sync();
    let again = FsWriter::mount(w.w.into_device().current(), WriteOptions::default()).unwrap();
    assert_eq!(again.domains().len(), 41);
    assert_eq!(again.domains()[33].usage, 1);
    // 41 × 128 octets : la table ne tient plus en ligne ; elle se compte
    // elle-même dans le domaine système (nœud + 2 blocs).
    let used = again.committed().superblock().used_blocks;
    assert_eq!(again.domains()[0].usage, used - 4 - 2 - 1 - 1);
}

#[test]
fn the_reserve_is_kept_for_the_system_and_for_removals() {
    let mut w = world(256);
    let dom = w.w.create_domain(u64::MAX, 1, 1, DomainKind::User).unwrap();
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    w.set_domain(d, dom).unwrap();
    w.sync();
    let sb = *w.w.committed().superblock();
    assert_eq!(sb.reserved_blocks, 32);
    // Le domaine d'un utilisateur s'arrête à la réserve.
    let mut n = 0u64;
    loop {
        let f = w.create(d, format!("f{n}").as_bytes(), false);
        if f.is_err() || w.write(f.unwrap(), 0, &[7; 16 * 4096]).is_err() {
            break;
        }
        n += 1;
        w.sync();
    }
    w.sync();
    let used = w.w.committed().superblock().used_blocks;
    assert!(used <= 256 - 32 && used > 256 - 32 - 20, "{used}");
    assert_eq!(
        w.create(d, b"encore", false)
            .and_then(|f| w.write(f, 0, &[1; 70_000])),
        Err(Error::NoSpace)
    );
    // Le système, lui, peut encore écrire ; et toute suppression passe.
    let s = w.create(OBJ_ROOT, b"journal", false).unwrap();
    w.write(s, 0, &[9; 8 * 4096]).unwrap();
    w.sync();
    for i in 0..n {
        w.remove(d, format!("f{i}").as_bytes()).unwrap();
        w.sync();
    }
    assert!(w.w.committed().superblock().used_blocks < 30);
}

#[test]
fn a_batch_is_all_or_nothing() {
    let mut w = world(128);
    let a = w.create(OBJ_ROOT, b"a", true).unwrap();
    let f = w.create(a, b"f", false).unwrap();
    w.write(f, 0, b"contenu").unwrap();
    w.sync();
    let before = w.m.paths();
    // La dernière opération échoue : rien des précédentes ne reste.
    let ops = [
        Op::CreateDir {
            dir: OBJ_ROOT,
            name: b"b",
        },
        Op::Rename {
            from_dir: a,
            from_name: b"f",
            to_dir: OBJ_ROOT,
            to_name: b"g",
            replace: false,
        },
        Op::Truncate { id: f, size: 3 },
        Op::Remove {
            dir: OBJ_ROOT,
            name: b"absent",
        },
    ];
    assert_eq!(w.apply(&ops), Err(Error::NotFound));
    assert_eq!(paths_of(&w.w).unwrap(), before);
    assert!(!w.w.pending());
    assert_eq!(w.apply(&ops[..3]), Ok(()));
    w.sync();
    assert_eq!(
        w.m.paths().get(b"g".as_slice()),
        Some(&Item::File(b"con".to_vec()))
    );
    // Bornes du lot.
    let many = vec![Op::Truncate { id: f, size: 3 }; 65];
    assert_eq!(w.apply(&many), Err(Error::BatchTooLarge));
    assert_eq!(w.apply(&many[..64]), Ok(()));
    let mut dirs = vec![a];
    for name in [b"c", b"d", b"e", b"h"] {
        dirs.push(w.create(OBJ_ROOT, name, true).unwrap());
    }
    let five: Vec<Op<'_>> = dirs
        .iter()
        .map(|d| Op::CreateDir {
            dir: *d,
            name: b"x",
        })
        .collect();
    assert_eq!(w.apply(&five), Err(Error::BatchTooLarge));
    assert_eq!(w.apply(&five[..4]), Ok(()));
    w.sync();
}

#[test]
fn renames_refuse_cycles_and_replace_atomically() {
    let mut w = world(128);
    let a = w.create(OBJ_ROOT, b"a", true).unwrap();
    let b = w.create(a, b"b", true).unwrap();
    let c = w.create(b, b"c", true).unwrap();
    w.sync();
    for to in [a, b, c] {
        assert_eq!(
            w.rename((OBJ_ROOT, b"a"), (to, b"z"), true),
            Err(Error::InvalidMove)
        );
    }
    let f = w.create(OBJ_ROOT, b"f", false).unwrap();
    w.write(f, 0, &[5; 20_000]).unwrap();
    let g = w.create(c, b"g", false).unwrap();
    w.write(g, 0, &[6; 30_000]).unwrap();
    w.sync();
    assert_eq!(
        w.rename((OBJ_ROOT, b"f"), (c, b"g"), false),
        Err(Error::Exists)
    );
    assert_eq!(
        w.rename((OBJ_ROOT, b"f"), (a, b"b"), true),
        Err(Error::NotAFile)
    );
    assert_eq!(
        w.rename((a, b"b"), (OBJ_ROOT, b"f"), true),
        Err(Error::NotADirectory)
    );
    assert_eq!(w.rename((OBJ_ROOT, b"a"), (OBJ_ROOT, b"a"), false), Ok(()));
    let used = w.w.committed().superblock().used_blocks;
    w.rename((OBJ_ROOT, b"f"), (c, b"g"), true).unwrap();
    w.sync();
    // Le fichier remplacé a rendu ses 9 blocs.
    assert_eq!(w.w.committed().superblock().used_blocks, used - 9);
    assert_eq!(w.w.stat(f, &mut budget()).unwrap().parent, c);
    assert_eq!(w.w.stat(g, &mut budget()), Err(Error::NotFound));
    assert_eq!(w.remove(a, b"b"), Err(Error::NotEmpty));
    let e = w.create(OBJ_ROOT, b"e", true).unwrap();
    w.create(e, b"plein", false).unwrap();
    assert_eq!(
        w.rename((b, b"c"), (OBJ_ROOT, b"e"), true),
        Err(Error::NotEmpty)
    );
    w.remove(e, b"plein").unwrap();
    w.rename((b, b"c"), (OBJ_ROOT, b"e"), true).unwrap();
    assert_eq!(w.w.stat(e, &mut budget()), Err(Error::NotFound));
    w.sync();
}

#[test]
fn nothing_pending_writes_nothing_and_discard_returns_to_the_last_generation() {
    let mut w = world(64);
    let report = w.w.sync().unwrap();
    assert_eq!((report.generation, report.blocks_written), (1, 0));
    assert!(w.w.committed().device().events().is_empty());
    let before = paths_of(&w.w).unwrap();
    let f =
        w.w.create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget())
            .unwrap();
    w.w.write_at(f, 0, &[1; 9000], &mut budget()).unwrap();
    w.w.create_domain(5, 1, 1, DomainKind::Data).unwrap();
    assert!(w.w.pending());
    w.w.discard().unwrap();
    assert!(!w.w.pending());
    assert_eq!(paths_of(&w.w).unwrap(), before);
    assert_eq!(w.w.domains().len(), 1);
    assert_eq!(w.w.sync().unwrap().blocks_written, 0);
    // L'identifiant abandonné est réattribué.
    assert_eq!(
        w.w.create(OBJ_ROOT, b"g", ObjectKind::File, &mut budget()),
        Ok(f)
    );
    let report = w.w.sync().unwrap();
    // Nœud, feuille et nœud de la racine, table des objets, domaines,
    // feuille et racine de la carte, superbloc et miroir.
    assert_eq!((report.generation, report.blocks_written), (2, 9));
}

#[test]
fn pending_changes_are_bounded_in_memory() {
    let opts = WriteOptions {
        max_pending: 100_000,
        ..WriteOptions::default()
    };
    let mut w = FsWriter::mount(empty(256), opts).unwrap();
    let f = w
        .create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget())
        .unwrap();
    w.write_at(f, 0, &[1; 65_536], &mut budget()).unwrap();
    assert_eq!(
        w.write_at(f, 65_536, &[2; 65_536], &mut budget()),
        Err(Error::PendingLimit)
    );
    w.sync().unwrap();
    w.write_at(f, 65_536, &[2; 65_536], &mut budget()).unwrap();
    w.sync().unwrap();
    assert_eq!(w.stat(f, &mut budget()).unwrap().size, 131_072);
}

/// Disque qui dit ne pas savoir rendre ses écritures durables.
struct Volatile(MemDevice);

impl BlockDevice for Volatile {
    fn block_count(&self) -> u64 {
        self.0.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.0.read_block(index, buf)
    }
}

impl BlockDeviceMut for Volatile {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        self.0.write_block(index, data)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.0.flush()
    }
    fn durable(&self) -> bool {
        false
    }
}

#[test]
fn a_disk_that_cannot_promise_durability_is_read_only_unless_allowed() {
    let mut w = FsWriter::mount(Volatile(empty(64)), WriteOptions::default()).unwrap();
    assert!(w.read_only());
    let refused = w.create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget());
    assert_eq!(refused, Err(Error::ReadOnly));
    assert_eq!(w.sync(), Err(Error::ReadOnly));
    assert_eq!(
        w.create_domain(1, 1, 1, DomainKind::Data),
        Err(Error::ReadOnly)
    );
    let opts = WriteOptions {
        allow_volatile: true,
        ..WriteOptions::default()
    };
    let mut w = FsWriter::mount(Volatile(empty(64)), opts).unwrap();
    assert!(!w.read_only());
    w.create(OBJ_ROOT, b"f", ObjectKind::File, &mut budget())
        .unwrap();
    assert_eq!(w.sync().unwrap().generation, 2);
}

#[test]
fn scrub_reads_everything_in_bounded_steps_and_repairs_superblock_copies() {
    let mut w = world(2048);
    let mut rng = Rng(11);
    let d = w.create(OBJ_ROOT, b"d", true).unwrap();
    for i in 0..60u32 {
        let f = w.create(d, format!("{i:0>150}").as_bytes(), false).unwrap();
        w.write(f, 0, &rng.bytes(4096 * (i as usize % 12))).unwrap();
    }
    let big = w.create(OBJ_ROOT, b"gros", false).unwrap();
    w.write(big, 0, &rng.bytes(3_000_000)).unwrap();
    w.sync();
    let used = w.w.committed().superblock().used_blocks;
    let scrub = |w: &mut World<SimDisk>| {
        let (mut cursor, mut steps, mut read) = (ScrubCursor::default(), 0u64, 0u64);
        let (mut errors, mut repaired) = (Vec::new(), 0u32);
        loop {
            let step = w.w.scrub_step(&mut cursor);
            assert!(step.blocks_read <= SCRUB_STEP_BLOCKS);
            assert!(!step.truncated);
            steps += 1;
            read += step.blocks_read;
            errors.extend(step.errors);
            repaired += u32::from(step.repaired);
            if step.done {
                return (steps, read, errors, repaired);
            }
            assert!(steps < 100);
        }
    };
    let (steps, read, errors, repaired) = scrub(&mut w);
    assert_eq!((errors, repaired), (Vec::new(), 0));
    // Tout bloc utilisé est lu au moins une fois, en plusieurs pas.
    assert!(read >= used && steps >= 2, "{read} {used} {steps}");
    // Un bloc de données abîmé, un bloc de dossier abîmé, le miroir du
    // superbloc effacé.
    let mut image = w.w.into_device().current();
    let fs = Filesystem::mount(&image).unwrap();
    let extent = fs.extents(big, &mut budget()).unwrap()[5];
    let dir = fs.node_pointer(d, &mut budget()).unwrap();
    let total = fs.superblock().total_blocks;
    let mirror = total - 2 + fs.superblock().generation % 2;
    image.block_mut(extent.physical + 3).unwrap()[100] ^= 1;
    image.block_mut(dir.block).unwrap()[40] ^= 1;
    *image.block_mut(mirror).unwrap() = [0u8; BLOCK_SIZE];
    let mut w = World {
        w: FsWriter::mount(SimDisk::new(image), WriteOptions::default()).unwrap(),
        ..w
    };
    let (_, _, errors, repaired) = scrub(&mut w);
    let bad = |block| Error::Corrupted {
        block,
        object: if block == dir.block { d } else { big },
        reason: FormatError::BadChecksum,
    };
    assert_eq!(errors, vec![bad(dir.block), bad(extent.physical)]);
    assert_eq!(repaired, 1);
    let image = w.w.into_device().current();
    let fs = Filesystem::mount(&image).unwrap();
    assert!(!fs.report().degraded());
}

#[test]
fn a_fragmented_volume_still_takes_a_large_file_in_pieces() {
    let mut w = world(256);
    let mut rng = Rng(21);
    for i in 0..90u32 {
        let f = w
            .create(OBJ_ROOT, format!("p{i:02}").as_bytes(), false)
            .unwrap();
        w.write(f, 0, &rng.bytes(4096)).unwrap();
    }
    w.sync();
    for i in (0..90u32).step_by(2) {
        w.remove(OBJ_ROOT, format!("p{i:02}").as_bytes()).unwrap();
    }
    w.sync();
    // 100 blocs : sept granules, que l'espace libre, en miettes de deux
    // blocs hors de la fin du volume, ne peut pas tous loger d'un tenant.
    let big = w.create(OBJ_ROOT, b"gros", false).unwrap();
    w.write(big, 0, &rng.bytes(100 * 4096)).unwrap();
    w.same();
    w.sync();
    let extents = w.w.committed().extents(big, &mut budget()).unwrap();
    assert!(extents.len() > 7, "{}", extents.len());
    assert!(extents.iter().any(|e| e.length < 4));
    let tree = u64::from(extents.len() > 96);
    assert_eq!(w.w.stat(big, &mut budget()).unwrap().blocks, 101 + tree);
    // Le fichier reste modifiable et supprimable.
    w.write(big, 5000, &rng.bytes(70_000)).unwrap();
    w.sync();
    w.remove(OBJ_ROOT, b"gros").unwrap();
    w.sync();
}

#[test]
fn a_tree_node_forced_by_fragmentation_is_charged_within_the_quota() {
    let mut w = world(1024);
    let mut rng = Rng(4);
    for i in 0..300u32 {
        let f = w
            .create(OBJ_ROOT, format!("p{i:03}").as_bytes(), false)
            .unwrap();
        w.write(f, 0, &rng.bytes(4096)).unwrap();
    }
    w.sync();
    // Un lest prend la fin du volume ; puis un petit fichier sur deux
    // disparaît : l'espace libre est en miettes d'un bloc (la réserve de
    // 128 blocs reste hors de portée du domaine).
    let free = 1024 - w.w.committed().superblock().used_blocks;
    let ballast = w.create(OBJ_ROOT, b"lest", false).unwrap();
    // (le plancher des libérations reste libre, 5.11).
    w.write(ballast, 0, &rng.bytes((free as usize - 40) * 4096))
        .unwrap();
    w.sync();
    for i in (0..300u32).step_by(2) {
        w.remove(OBJ_ROOT, format!("p{i:03}").as_bytes()).unwrap();
    }
    w.sync();
    // Dossier, feuille, nœud du fichier, 130 blocs : 133, la limite.
    let d = w.quota(133);
    let dom = w.w.stat(d, &mut budget()).unwrap().domain as usize;
    let f = w.create(d, b"f", false).unwrap();
    w.write(f, 0, &rng.bytes(130 * 4096)).unwrap();
    assert_eq!(w.w.domains()[dom].usage, 133);
    // Plus de 96 étendues : il faut un nœud d'arbre, que le domaine n'a
    // pas. Refus sans effet, volume toujours en écriture.
    assert_eq!(w.w.sync(), Err(Error::QuotaExceeded));
    assert!(!w.w.read_only() && w.w.pending());
    assert_eq!(w.w.domains()[dom].usage, 133);
    assert_eq!(w.w.sync(), Err(Error::QuotaExceeded));
    assert_eq!(w.w.domains()[dom].usage, 133);
    w.w.set_limit(dom as u32, 134).unwrap();
    w.sync();
    assert_eq!(w.w.domains()[dom].usage, 134);
    assert_eq!(w.w.stat(f, &mut budget()).unwrap().blocks, 132);
    assert!(w.w.committed().extents(f, &mut budget()).unwrap().len() > 96);
}

#[test]
fn scrub_reads_the_space_map_and_a_failed_repair_leaves_a_read_only_volume() {
    let mut w = world(128);
    let f = w.create(OBJ_ROOT, b"f", false).unwrap();
    w.write(f, 0, &[1; 9000]).unwrap();
    w.sync();
    let sb = *w.w.committed().superblock();
    let image = w.w.into_device().current();
    // Un bit de la racine de la carte d'espace : la vérification le dit.
    let mut bad = image.clone();
    bad.block_mut(sb.space_map.block).unwrap()[200] ^= 4;
    let mut wr = FsWriter::mount(SimDisk::new(bad), WriteOptions::default()).unwrap();
    let step = wr.scrub_step(&mut ScrubCursor::default());
    assert!(step.done && step.repaired == 0);
    assert!(
        matches!(
            step.errors[..],
            [Error::Corrupted {
                block,
                reason: FormatError::BadChecksum,
                ..
            }] if block == sb.space_map.block
        ),
        "{:?}",
        step.errors
    );
    // Le miroir du superbloc effacé, et la réparation qui échoue à
    // l'écriture, puis au vidage : rien n'est dit réparé, lecture seule.
    let mirror = sb.total_blocks - 2 + sb.generation % 2;
    for flush in [false, true] {
        let mut broken = image.clone();
        *broken.block_mut(mirror).unwrap() = [0u8; BLOCK_SIZE];
        let mut disk = SimDisk::new(broken);
        if flush {
            disk.fail_flush_number(0);
        } else {
            disk.fail_write_number(0);
        }
        let mut wr = FsWriter::mount(disk, WriteOptions::default()).unwrap();
        let step = wr.scrub_step(&mut ScrubCursor::default());
        assert_eq!(step.repaired, 0, "vidage {flush}");
        assert_eq!(step.errors, vec![Error::Io], "vidage {flush}");
        assert!(wr.read_only());
        assert_eq!(wr.sync(), Err(Error::ReadOnly));
    }
}

#[test]
fn scrub_reports_at_most_64_errors_a_step_and_says_when_it_kept_some_quiet() {
    let mut w = world(512);
    let mut files = Vec::new();
    for i in 0..70u32 {
        let f = w
            .create(OBJ_ROOT, format!("f{i:02}").as_bytes(), false)
            .unwrap();
        w.write(f, 0, &[i as u8; 4096]).unwrap();
        files.push(f);
    }
    w.sync();
    let mut image = w.w.into_device().current();
    let fs = Filesystem::mount(&image).unwrap();
    let blocks: Vec<u64> = files
        .iter()
        .map(|f| fs.extents(*f, &mut budget()).unwrap()[0].physical)
        .collect();
    // 65 fichiers abîmés : un de trop pour un pas.
    for b in &blocks[..65] {
        image.block_mut(*b).unwrap()[7] ^= 1;
    }
    let mut wr = FsWriter::mount(SimDisk::new(image.clone()), WriteOptions::default()).unwrap();
    let step = wr.scrub_step(&mut ScrubCursor::default());
    assert!(step.done && step.truncated);
    assert_eq!(step.errors.len(), 64);
    // 64 : tous dits, rien de tu.
    image.block_mut(blocks[64]).unwrap()[7] ^= 1;
    let mut wr = FsWriter::mount(SimDisk::new(image), WriteOptions::default()).unwrap();
    let step = wr.scrub_step(&mut ScrubCursor::default());
    assert!(step.done && !step.truncated);
    assert_eq!(step.errors.len(), 64);
}

/// Trois feuilles de carte aux blocs croisés (`tangled`) : la validation
/// vide la feuille 1 pendant qu'elle réécrit la carte, rend aussitôt le
/// bloc qu'elle venait de lui allouer, et laisse une carte exacte où la
/// feuille 1 n'existe plus.
#[test]
fn a_map_leaf_emptied_while_the_map_is_rewritten_gives_its_new_block_back() {
    let image = tangled();
    assert!(sound(&image).is_empty());
    let mut w = World::new(image);
    let f = w.create(OBJ_ROOT, b"f", false).unwrap();
    w.write(f, 0, &[7; 5000]).unwrap();
    w.sync();
    w.same();
    let image = w.w.into_device();
    assert_eq!(sound(&image).len(), 1);
    let fs = Filesystem::mount(&image).unwrap();
    let sb = fs.superblock();
    let mut root = [0u8; BLOCK_SIZE];
    image.read_block(sb.space_map.block, &mut root).unwrap();
    // Feuille 1 disparue, toute la carte revenue dans la feuille 0.
    assert_eq!(radix_entry(&root, 1), Ok(None));
    assert!(sb.space_map.block < BITMAP_BITS);
    for leaf in [0, 2] {
        assert!(radix_entry(&root, leaf).unwrap().unwrap().block < BITMAP_BITS);
    }
}
