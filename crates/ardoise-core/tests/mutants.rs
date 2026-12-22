//! Tests écrits pour tuer les mutations que la campagne de `cargo mutants`
//! du jalon A.1 avait laissées survivre dans `ardoise-core` (chaque test
//! cite la mutation).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_core::*;
use ardoise_format::{BLOCK_SIZE, Block};
use common::*;

/// budget.rs : `Budget::remaining` remplacé par une constante.
#[test]
fn budget_remaining_counts_down() {
    let mut b = Budget::new(5);
    assert_eq!(b.remaining(), 5);
    b.take(2).unwrap();
    assert_eq!((b.used(), b.remaining()), (2, 3));
    assert_eq!(b.take(4), Err(Error::WorkLimit));
    assert_eq!(b.remaining(), 3);
    b.take(3).unwrap();
    assert_eq!(b.remaining(), 0);
}

/// device.rs : `MemDevice::to_bytes` et la lecture par référence
/// remplacées par des constantes.
#[test]
fn mem_device_bytes_and_reads_through_a_reference() {
    let mut d = MemDevice::new(3);
    d.block_mut(1).unwrap()[7] = 42;
    let bytes = d.to_bytes();
    assert_eq!(bytes.len(), 3 * BLOCK_SIZE);
    assert_eq!(bytes[BLOCK_SIZE + 7], 42);
    assert_eq!(MemDevice::from_bytes(&bytes), d);
    let r = &d;
    let mut buf: Block = [0xFF; BLOCK_SIZE];
    BlockDevice::read_block(&r, 1, &mut buf).unwrap();
    assert_eq!(buf[7], 42);
    assert_eq!(buf[8], 0);
    assert!(BlockDevice::read_block(&r, 3, &mut buf).is_err());
    assert_eq!(BlockDevice::block_count(&r), 3);
}

/// fs.rs : `path.len() > MAX_PATH_LEN` changé en `>=`.
#[test]
fn a_path_of_exactly_the_limit_is_resolved() {
    let dev = image(&[("a", b"x")], 128);
    let fs = Filesystem::mount(&dev).unwrap();
    // `a` précédé de barres : composants vides ignorés.
    let mut path = vec![b'/'; MAX_PATH_LEN - 1];
    path.push(b'a');
    assert!(fs.resolve(&path, &mut budget()).is_ok());
    let mut longer = vec![b'/'; MAX_PATH_LEN];
    longer.push(b'a');
    assert_eq!(
        fs.resolve(&longer, &mut budget()).map(|_| ()),
        Err(Error::InvalidName)
    );
}

/// build.rs : `end > w.end` changé en `>=` (un volume rempli exactement).
/// Une trentaine de constructions : trop lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn build_may_fill_the_volume_exactly() {
    let spec: Vec<(String, Vec<u8>)> = (0..6)
        .map(|i| (format!("f{i}"), bytes(i, 40_000 + 4096 * i as usize)))
        .collect();
    let spec_ref: Vec<(&str, &[u8])> = spec
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_slice()))
        .collect();
    let t = tree(&spec_ref);
    // Plus petit volume qui accepte l'arborescence.
    let mut found = None;
    for total in 64..256u64 {
        let mut dev = MemDevice::new(total);
        if let Ok(r) = build(&mut dev, &t, &options(total)) {
            found = Some((total, r));
            break;
        }
    }
    let (total, report) = found.expect("aucune taille ne convient");
    assert!(total > 64, "arborescence trop petite pour le test");
    let mut dev = MemDevice::new(total - 1);
    assert_eq!(
        build(&mut dev, &t, &options(total - 1)).map(|_| ()),
        Err(BuildError::NoSpace)
    );
    // Au plus petit volume, chaque bloc sert.
    assert_eq!(report.used_blocks, total);
}

/// build.rs : `/` changé en `*` dans `default_reserve`.
#[test]
fn default_reserve_follows_the_rule() {
    for (n, r) in [
        (1000u64, 125u64),
        (40_000, 4096),
        (250_000, 5000),
        (1_000_000, 20_000),
        (1 << 30, 262_144),
    ] {
        assert_eq!(default_reserve(n), r, "{n} blocs");
    }
}

/// Niveau de la racine de l'arbre du dossier `path`.
fn dir_root_level(dev: &MemDevice, path: &[u8]) -> u8 {
    let fs = Filesystem::mount(dev).unwrap();
    let (id, _) = fs.resolve(path, &mut budget()).unwrap();
    let p = fs.node_pointer(id, &mut budget()).unwrap();
    let node = ardoise_format::ObjectNode::decode(dev.block(p.block).unwrap()).unwrap();
    match node.content {
        ardoise_format::NodeContent::Directory(Some(root)) => root.level,
        other => panic!("{other:?}"),
    }
}

/// build.rs : `used + s > NODE_SPACE` changé en `>=` dans `pack` (une
/// feuille remplie à l'octet).
#[test]
fn build_fills_a_dir_leaf_exactly() {
    let names = |n: u8| -> Vec<(String, Vec<u8>)> {
        (0..n)
            .map(|i| {
                let mut name = String::from(char::from(b'a' + i));
                name.push_str(&"z".repeat(242));
                (format!("d/{name}"), vec![])
            })
            .collect()
    };
    for (n, level) in [(16u8, 0u8), (17, 1)] {
        let spec = names(n);
        let spec_ref: Vec<(&str, &[u8])> = spec
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_slice()))
            .collect();
        let dev = image(&spec_ref, 128);
        assert_eq!(dir_root_level(&dev, b"d"), level, "{n} noms");
    }
}

/// build.rs : `len > MAX_DIR_ENTRIES` changé en `>=` (un dossier de 65 536
/// entrées se construit, et se vérifie). Trop lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn build_accepts_a_directory_of_the_maximal_size() {
    let mut d = Dir::new();
    for i in 0..ardoise_format::MAX_DIR_ENTRIES {
        d.entries
            .insert(format!("{i:05x}").into_bytes(), Entry::File(Vec::new()));
    }
    let mut root = Dir::new();
    root.entries.insert(b"d".to_vec(), Entry::Dir(d.clone()));
    let total = 70_000;
    let mut dev = MemDevice::new(total);
    build(&mut dev, &root, &options(total)).unwrap();
    // Le volume couvre trois feuilles de la carte d'espace (build.rs :
    // `/` changé en `*` dans `map_blocks` compterait des blocs de radix
    // qui n'existent pas) : la vérification complète doit être propre.
    let fs = Filesystem::mount(&dev).unwrap();
    let report = check(&fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.files, ardoise_format::MAX_DIR_ENTRIES);
    d.entries.insert(b"zzzzz".to_vec(), Entry::File(Vec::new()));
    root.entries.insert(b"d".to_vec(), Entry::Dir(d));
    let mut dev = MemDevice::new(total);
    assert_eq!(
        build(&mut dev, &root, &options(total)).map(|_| ()),
        Err(BuildError::DirectoryTooLarge)
    );
}

/// Réécrit le nœud de l'objet `id` (volume dont le radix a une hauteur 1)
/// par `edit`, puis recalcule les sommes jusqu'aux deux copies du
/// superbloc de la génération 1.
fn rewrite_node(dev: &mut MemDevice, id: u64, edit: impl FnOnce(&mut Block)) {
    use ardoise_format::crc32c::crc32c;
    let n = dev.block_count();
    let sb_block = *dev.block(1).unwrap();
    let table = u64::from_le_bytes(sb_block[64..72].try_into().unwrap());
    assert_eq!(sb_block[64 + 25], 0, "radix de hauteur 1 attendu");
    let leaf = *dev.block(table).unwrap();
    let at = 32 + 32 * usize::try_from(id).unwrap();
    let node_block = u64::from_le_bytes(leaf[at..at + 8].try_into().unwrap());
    let node = dev.block_mut(node_block).unwrap();
    edit(node);
    let sum = u64::from(crc32c(node));
    let leaf = dev.block_mut(table).unwrap();
    leaf[at + 16..at + 24].copy_from_slice(&sum.to_le_bytes());
    let sum = u64::from(crc32c(leaf));
    for (pos, copy) in [(1u64, 0u8), (n - 1, 1)] {
        let sb = dev.block_mut(pos).unwrap();
        sb[64 + 16..64 + 24].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(sb[12], copy);
        let s = u64::from(crc32c(&sb[..4088]));
        sb[4088..].copy_from_slice(&s.to_le_bytes());
    }
}

/// check.rs : `domains` remplacé par `()` (usage d'un domaine faux).
#[test]
fn check_reports_a_wrong_domain_usage() {
    let mut dev = image(&[("a", b"x"), ("b/c", &[7u8; 5000])], 128);
    {
        let fs = Filesystem::mount(&dev).unwrap();
        assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
    }
    // Table des domaines en ligne : domaine 0 aux octets 96..128, usage à 8.
    rewrite_node(&mut dev, ardoise_format::OBJ_DOMAINS, |b| {
        let usage = u64::from_le_bytes(b[104..112].try_into().unwrap());
        b[104..112].copy_from_slice(&(usage + 1).to_le_bytes());
    });
    let fs = Filesystem::mount(&dev).unwrap();
    let report = check(&fs, &CheckLimits::default());
    assert!(
        report.errors.iter().any(|e| matches!(
            e,
            Error::Corrupted {
                reason: ardoise_format::FormatError::UsageMismatch,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
}

/// fs.rs : `s.generation > cur.generation` changé en `>=` au montage (à
/// génération égale, le primaire l'emporte sur son miroir).
#[test]
fn at_equal_generation_the_primary_wins() {
    use ardoise_format::crc32c::crc32c;
    let mut dev = image(&[("a", b"x")], 128);
    let primary_time = Filesystem::mount(&dev).unwrap().superblock().commit_time;
    let mirror = dev.block_mut(127).unwrap();
    mirror[136..144].copy_from_slice(&(primary_time + 1).to_le_bytes());
    let s = u64::from(crc32c(&mirror[..4088]));
    mirror[4088..].copy_from_slice(&s.to_le_bytes());
    let fs = Filesystem::mount(&dev).unwrap();
    assert_eq!(fs.superblock().commit_time, primary_time);
    assert!(fs.report().disagreement);
}

/// build.rs : `nodes.len() > 1` changé en `<` (arbre d'étendues à deux
/// niveaux : plus de 127 étendues). Trop lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn a_file_with_a_two_level_extent_tree_round_trips() {
    let content = bytes(9, 128 * 65536 + 1);
    let dev = image(&[("gros", &content)], 2300);
    let fs = Filesystem::mount(&dev).unwrap();
    let (id, _) = fs.resolve(b"gros", &mut budget()).unwrap();
    assert_eq!(fs.extents(id, &mut budget()).unwrap().len(), 129);
    assert_eq!(read_all(&fs, id), content);
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
}

/// build.rs : `reserved > total / 2` changé en `>=`.
#[test]
fn the_reserve_may_reach_half_the_volume() {
    let t = tree(&[("a", b"x")]);
    for (reserve, ok) in [(64u64, true), (65, false)] {
        let mut o = options(128);
        o.reserved_blocks = Some(reserve);
        let mut dev = MemDevice::new(128);
        let r = build(&mut dev, &t, &o).map(|_| ());
        if ok {
            assert_eq!(r, Ok(()));
        } else {
            assert_eq!(r, Err(BuildError::BadReserve));
        }
    }
}

/// fs.rs : `out.len() < max` changé en `<=` dans `list` (une feuille de
/// trop lue une fois la page pleine).
#[test]
fn a_full_page_reads_no_further_leaf() {
    // 300 noms : deux feuilles au moins.
    let names: Vec<String> = (0..300).map(|i| format!("n{i:04}")).collect();
    let spec: Vec<(String, &[u8])> = names.iter().map(|n| (format!("d/{n}"), &b""[..])).collect();
    let spec_ref: Vec<(&str, &[u8])> = spec.iter().map(|(p, c)| (p.as_str(), *c)).collect();
    let dev = image(&spec_ref, 512);
    let fs = Filesystem::mount(&dev).unwrap();
    let (dir, _) = fs.resolve(b"d", &mut budget()).unwrap();
    let mut by_list = budget();
    let page = fs.list(dir, None, 1, &mut by_list).unwrap();
    assert_eq!(page.len(), 1);
    let mut by_lookup = budget();
    fs.lookup(dir, &page[0].name, &mut by_lookup).unwrap();
    assert_eq!(by_list.used(), by_lookup.used());
}

/// check.rs : `errors.len() < max_errors` changé en `<=` ; aussi le
/// plafond lui-même.
#[test]
fn check_reports_at_most_max_errors() {
    let mut dev = image(&[("a", &[1u8; 5000]), ("b", &[2u8; 5000])], 128);
    let blocks: Vec<u64> = {
        let fs = Filesystem::mount(&dev).unwrap();
        [&b"a"[..], b"b"]
            .iter()
            .map(|p| {
                let (id, _) = fs.resolve(p, &mut budget()).unwrap();
                fs.extents(id, &mut budget()).unwrap()[0].physical
            })
            .collect()
    };
    for b in blocks {
        dev.block_mut(b).unwrap()[0] ^= 0xFF;
    }
    let fs = Filesystem::mount(&dev).unwrap();
    let all = check(&fs, &CheckLimits::default());
    assert_eq!(all.errors.len(), 2, "{:?}", all.errors);
    assert!(!all.truncated);
    for max in [0usize, 1] {
        let limits = CheckLimits {
            max_errors: max,
            ..CheckLimits::default()
        };
        let r = check(&fs, &limits);
        assert_eq!(r.errors.len(), max);
        assert!(r.truncated);
    }
}

/// fs.rs : `logical × 4096 < end` changé en `<=` dans `read_content`
/// (une descente de l'arbre d'étendues de trop quand la lecture finit sur
/// une borne d'étendue). Trop lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn a_read_ending_on_an_extent_boundary_reads_nothing_more() {
    let content = bytes(5, 97 * 65536 + 1);
    let dev = image(&[("f", &content)], 2048);
    let fs = Filesystem::mount(&dev).unwrap();
    let (id, _) = fs.resolve(b"f", &mut budget()).unwrap();
    let used = |len: usize| {
        let mut b = budget();
        let mut buf = vec![0u8; len];
        assert_eq!(fs.read_at(id, 0, &mut buf, &mut b).unwrap(), len);
        assert_eq!(buf[..], content[..len]);
        b.used()
    };
    assert_eq!(used(65536), used(65535));
}

/// Réécrit les deux copies du superbloc de la génération 1 par `edit`,
/// somme recalculée.
fn rewrite_superblock(dev: &mut MemDevice, edit: impl Fn(&mut Block)) {
    use ardoise_format::crc32c::crc32c;
    let n = dev.block_count();
    for pos in [1u64, n - 1] {
        let sb = dev.block_mut(pos).unwrap();
        edit(sb);
        let s = u64::from(crc32c(&sb[..4088]));
        sb[4088..].copy_from_slice(&s.to_le_bytes());
    }
}

/// check.rs (`… || id >= next_object` changé en `&&`) et fs.rs
/// (`id == 0 || id >= next_object` changé en `&&`) : un objet présent dans
/// la table au-delà du prochain identifiant annoncé.
#[test]
fn objects_beyond_next_object_do_not_exist() {
    let mut dev = image(&[("a", b"1"), ("b", b"2"), ("c", b"3")], 128);
    let (last, next) = {
        let fs = Filesystem::mount(&dev).unwrap();
        let (id, _) = fs.resolve(b"c", &mut budget()).unwrap();
        (id, fs.superblock().next_object)
    };
    assert_eq!(next, last + 1);
    rewrite_superblock(&mut dev, |sb| {
        sb[128..136].copy_from_slice(&last.to_le_bytes())
    });
    let fs = Filesystem::mount(&dev).unwrap();
    assert_eq!(fs.superblock().next_object, last);
    assert_eq!(
        fs.stat(last, &mut budget()).map(|_| ()),
        Err(Error::NotFound)
    );
    let report = check(&fs, &CheckLimits::default());
    assert!(
        report.errors.iter().any(|e| matches!(
            e,
            Error::Corrupted {
                object,
                reason: ardoise_format::FormatError::BadObjectId,
                ..
            } if *object == last
        )),
        "{:?}",
        report.errors
    );
}

/// check.rs : `id == 0 || (réservé) || …` changé en `&&` : une entrée de
/// la table à un identifiant réservé (4 à 15).
#[test]
fn a_reserved_identifier_in_the_table_is_refused() {
    use ardoise_format::crc32c::crc32c;
    let mut dev = image(&[("a", b"1")], 128);
    let table = u64::from_le_bytes(dev.block(1).unwrap()[64..72].try_into().unwrap());
    let leaf = dev.block_mut(table).unwrap();
    // L'entrée 5 désigne le nœud de l'objet 16 (en-tête : une entrée de
    // plus).
    let (src, dst) = (32 + 32 * 16, 32 + 32 * 5);
    let entry: [u8; 32] = leaf[src..src + 32].try_into().unwrap();
    leaf[dst..dst + 32].copy_from_slice(&entry);
    let count = u32::from_le_bytes(leaf[4..8].try_into().unwrap());
    leaf[4..8].copy_from_slice(&(count + 1).to_le_bytes());
    let sum = u64::from(crc32c(leaf));
    rewrite_superblock(&mut dev, |sb| {
        sb[80..88].copy_from_slice(&sum.to_le_bytes())
    });
    let fs = Filesystem::mount(&dev).unwrap();
    let report = check(&fs, &CheckLimits::default());
    assert!(
        report.errors.iter().any(|e| matches!(
            e,
            Error::Corrupted {
                object: 5,
                reason: ardoise_format::FormatError::BadObjectId,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
}

/// check.rs : `!=` changé en `==` dans la recherche du premier bit faux de
/// la carte d'espace, `^` en `|` (le bloc rapporté : le premier bit qui
/// diffère, pas le premier bit posé de l'octet).
#[test]
fn a_wrong_space_map_bit_is_reported_at_its_block() {
    use ardoise_format::crc32c::crc32c;
    // Le bloc 100 est libre : on le marque alloué ; le bloc 3 est alloué,
    // comme les blocs 0 à 2 du même octet : on le marque libre.
    for (block, used) in [(100u64, false), (3, true)] {
        let mut dev = image(&[("a", b"1")], 128);
        let sb = *dev.block(1).unwrap();
        assert_eq!(sb[96 + 25], 0, "carte de hauteur 1 attendue");
        let root = u64::from_le_bytes(sb[96..104].try_into().unwrap());
        let leaf = u64::from_le_bytes(dev.block(root).unwrap()[32..40].try_into().unwrap());
        // Bits après l'en-tête, compte de l'en-tête suivi.
        let bits = dev.block_mut(leaf).unwrap();
        let (at, mask) = (32 + (block / 8) as usize, 1u8 << (block % 8));
        assert_eq!(bits[at] & mask != 0, used, "bloc {block}");
        let count = u32::from_le_bytes(bits[4..8].try_into().unwrap());
        if used {
            assert_eq!(bits[at] & 0b0111, 0b0111, "blocs 0 à 2 alloués");
            bits[at] &= !mask;
            bits[4..8].copy_from_slice(&(count - 1).to_le_bytes());
        } else {
            bits[at] |= mask;
            bits[4..8].copy_from_slice(&(count + 1).to_le_bytes());
        }
        let sum = u64::from(crc32c(bits));
        let r = dev.block_mut(root).unwrap();
        r[32 + 16..32 + 24].copy_from_slice(&sum.to_le_bytes());
        let sum = u64::from(crc32c(r));
        rewrite_superblock(&mut dev, |sb| {
            sb[112..120].copy_from_slice(&sum.to_le_bytes())
        });
        let fs = Filesystem::mount(&dev).unwrap();
        let report = check(&fs, &CheckLimits::default());
        assert!(
            report.errors.iter().any(|e| matches!(
                e,
                Error::Corrupted {
                    block: b,
                    reason: ardoise_format::FormatError::SpaceMapMismatch,
                    ..
                } if *b == block
            )),
            "bloc {block} : {:?}",
            report.errors
        );
    }
}

/// fs.rs : `check_bounds` remplacé par `Ok(())` (une feuille dont les clés
/// sortent des bornes que lui donne son parent).
#[test]
fn a_leaf_outside_its_parent_bounds_is_corrupt() {
    use ardoise_format::crc32c::crc32c;
    let spec: Vec<(String, Vec<u8>)> = (0..17u8)
        .map(|i| {
            let mut name = String::from(char::from(b'a' + i));
            name.push_str(&"z".repeat(242));
            (format!("d/{name}"), vec![])
        })
        .collect();
    let spec_ref: Vec<(&str, &[u8])> = spec
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_slice()))
        .collect();
    // Deuxième clé du nœud interne : « q… » devient « r… » (la feuille
    // qu'elle désigne commence sous sa borne basse) ou « qy… » (la feuille
    // commence au-dessus : la première clé doit égaler la borne, m10).
    for (at, byte) in [(2usize, b'r'), (3, b'y')] {
        let mut dev = image(&spec_ref, 128);
        let (dir, root) = {
            let fs = Filesystem::mount(&dev).unwrap();
            let (dir, _) = fs.resolve(b"d", &mut budget()).unwrap();
            let p = fs.node_pointer(dir, &mut budget()).unwrap();
            let node = ardoise_format::ObjectNode::decode(dev.block(p.block).unwrap()).unwrap();
            let ardoise_format::NodeContent::Directory(Some(root)) = node.content else {
                panic!("dossier attendu");
            };
            (dir, root)
        };
        assert_eq!(root.level, 1);
        let inner = dev.block_mut(root.block).unwrap();
        let second = 32 + 34 + 243;
        assert_eq!(
            (inner[second], inner[second + 1], inner[second + 2]),
            (243, 0, b'q')
        );
        inner[second + at] = byte;
        let sum = u64::from(crc32c(inner));
        rewrite_node(&mut dev, dir, |b| {
            b[112..120].copy_from_slice(&sum.to_le_bytes())
        });
        let fs = Filesystem::mount(&dev).unwrap();
        let out_of_bounds = |r: Result<(), Error>| {
            matches!(
                r,
                Err(Error::Corrupted {
                    reason: ardoise_format::FormatError::KeyOutOfBounds,
                    ..
                })
            )
        };
        assert!(
            out_of_bounds(fs.list(dir, None, 100, &mut budget()).map(|_| ())),
            "octet {at}"
        );
        let report = check(&fs, &CheckLimits::default());
        assert!(
            report.errors.iter().any(|e| out_of_bounds(Err(*e))),
            "octet {at} : {:?}",
            report.errors
        );
    }
}

/// check.rs, `reachability` : `r.id == OBJ_ROOT` changé en `!=`,
/// `r.id < FIRST_USER_OBJECT` en `==` (tout objet, ou l'objet 16, tenu pour
/// atteint), bras `BAD | WALKING` supprimé (la remontée tournerait sans
/// fin), `>=` changé en `<` dans `set_state`. Deux dossiers qui se
/// désignent l'un l'autre, chacun parent de l'autre, forment une boucle
/// détachée de la racine : les deux, et le fichier qu'elle a chassé, sont
/// orphelins.
#[test]
fn a_subtree_detached_by_a_parent_cycle_is_orphaned() {
    use ardoise_format::crc32c::crc32c;
    let mut dev = image(&[("a/b/f", b"x")], 128);
    let (a, b, f, leaf) = {
        let fs = Filesystem::mount(&dev).unwrap();
        let id = |p: &[u8]| fs.resolve(p, &mut budget()).unwrap().0;
        let b = id(b"a/b");
        let p = fs.node_pointer(b, &mut budget()).unwrap();
        let node = ardoise_format::ObjectNode::decode(dev.block(p.block).unwrap()).unwrap();
        let ardoise_format::NodeContent::Directory(Some(leaf)) = node.content else {
            panic!("dossier attendu");
        };
        (id(b"a"), b, id(b"a/b/f"), leaf.block)
    };
    assert_eq!(a, 16, "le premier objet ordinaire, cible de la mutation");
    // a a pour parent b ; l'unique entrée de b, « f », désigne a.
    rewrite_node(&mut dev, a, |n| n[64..72].copy_from_slice(&b.to_le_bytes()));
    let l = dev.block_mut(leaf).unwrap();
    assert_eq!(&l[32..40], &f.to_le_bytes());
    l[32..40].copy_from_slice(&a.to_le_bytes());
    l[40] = 2;
    let sum = u64::from(crc32c(l));
    rewrite_node(&mut dev, b, |n| {
        n[112..120].copy_from_slice(&sum.to_le_bytes())
    });
    let fs = Filesystem::mount(&dev).unwrap();
    let report = check(&fs, &CheckLimits::default());
    for id in [a, b, f] {
        assert!(
            report.errors.iter().any(|e| matches!(
                e,
                Error::Corrupted {
                    object,
                    reason: ardoise_format::FormatError::OrphanObject,
                    ..
                } if *object == id
            )),
            "{id} : {:?}",
            report.errors
        );
    }
}

/// fs.rs et check.rs : la première clé d'un sous-arbre d'étendues égale la
/// clé qui le désigne (format v2, 5.10 ; relecture n° 1, m10) — ici, une
/// étendue sous la borne basse de sa feuille. Trop lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn an_extent_below_its_leaf_bound_is_corrupt() {
    use ardoise_format::crc32c::crc32c;
    let content = bytes(9, 128 * 65536 + 1);
    let mut dev = image(&[("gros", &content)], 2300);
    let (id, root) = {
        let fs = Filesystem::mount(&dev).unwrap();
        let (id, _) = fs.resolve(b"gros", &mut budget()).unwrap();
        let p = fs.node_pointer(id, &mut budget()).unwrap();
        let node = ardoise_format::ObjectNode::decode(dev.block(p.block).unwrap()).unwrap();
        let ardoise_format::NodeContent::ExtentTree(root) = node.content else {
            panic!("arbre d'étendues attendu");
        };
        (id, root)
    };
    assert_eq!(root.level, 1);
    // Clé de la deuxième feuille (feuilles égalisées : 129 étendues en deux
    // feuilles, la première en a 65) augmentée de 1.
    let inner = dev.block_mut(root.block).unwrap();
    let key = u32::from_le_bytes(inner[72..76].try_into().unwrap());
    assert_eq!(key, 65 * 16);
    inner[72..76].copy_from_slice(&(key + 1).to_le_bytes());
    let sum = u64::from(crc32c(inner));
    rewrite_node(&mut dev, id, |b| {
        b[112..120].copy_from_slice(&sum.to_le_bytes())
    });
    let fs = Filesystem::mount(&dev).unwrap();
    let mut buf = vec![0u8; 4096];
    assert!(matches!(
        fs.read_at(id, u64::from(key) * 4096, &mut buf, &mut budget()),
        Err(Error::Corrupted {
            reason: ardoise_format::FormatError::KeyOutOfBounds,
            ..
        })
    ));
    // La vérification complète voit la même faute (check.rs, bornes des
    // sous-arbres d'étendues).
    let report = check(&fs, &CheckLimits::default());
    assert!(
        report.errors.iter().any(|e| matches!(
            e,
            Error::Corrupted {
                reason: ardoise_format::FormatError::KeyOutOfBounds,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
}

/// check.rs, `charge` : `>` changé en `>=` (un plafond de mémoire égal à la
/// mémoire employée suffit), `WINDOW_COST` faux, `room` qui ne débite
/// rien ; un octet de moins arrête la vérification sur
/// `MemoryLimit`, jamais sur une allocation.
#[test]
fn check_memory_ceiling_is_inclusive() {
    let dev = image(&[("a/b", b"x"), ("c", b"yz")], 128);
    let fs = Filesystem::mount(&dev).unwrap();
    let full = check(&fs, &CheckLimits::default());
    assert!(full.errors.is_empty(), "{:?}", full.errors);
    assert!(full.memory > 0);
    let at = |max_memory| {
        check(
            &fs,
            &CheckLimits {
                max_memory,
                ..CheckLimits::default()
            },
        )
    };
    // Un bit par bloc, par fenêtres de 32 512 blocs (4 064 octets, plus 64
    // pour le nœud qui la range) : check.rs, `WINDOW_COST`.
    assert_eq!(
        ardoise_core::memory_bound(3 * 32_512, u64::MAX, 0, 0, 0),
        3 * 4128
    );
    assert_eq!(
        ardoise_core::memory_bound(3 * 32_512 + 1, 2, 1, 1, 1),
        2 * 4128 + 48 + 80 + 64
    );
    // Une fenêtre, plus les fiches des objets et des dossiers (check.rs,
    // `room` : la capacité ajoutée aux tableaux est débitée).
    assert!(
        full.memory > 4128 + 48 && full.memory < 2 * 4128,
        "{}",
        full.memory
    );
    let exact = at(full.memory);
    assert!(exact.errors.is_empty(), "{:?}", exact.errors);
    assert_eq!(exact.memory, full.memory);
    let short = at(full.memory - 1);
    assert!(
        short.errors.contains(&Error::MemoryLimit),
        "{:?}",
        short.errors
    );
    assert!(short.memory < full.memory);
}

/// check.rs, `extent` : `<` changé en `>` (un trou entre deux étendues pris
/// pour un chevauchement). Un fichier dont la dernière étendue est décalée
/// d'un bloc, taille agrandie d'autant, a un trou d'un bloc : il est sain,
/// et le trou se lit en zéros.
#[test]
fn a_hole_between_extents_is_sound() {
    let content = bytes(4, 16 * 4096 + 1);
    let mut dev = image(&[("creux", &content)], 128);
    let id = {
        let fs = Filesystem::mount(&dev).unwrap();
        fs.resolve(b"creux", &mut budget()).unwrap().0
    };
    rewrite_node(&mut dev, id, |n| {
        // Rangement 1 : deux étendues dans la charge, [0, 16) puis [16, 17).
        assert_eq!(n[33], 1);
        assert_eq!(&n[128..132], &16u32.to_le_bytes());
        n[128..132].copy_from_slice(&17u32.to_le_bytes());
        let size = u64::from_le_bytes(n[40..48].try_into().unwrap()) + 4096;
        n[40..48].copy_from_slice(&size.to_le_bytes());
    });
    let fs = Filesystem::mount(&dev).unwrap();
    let report = check(&fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let mut buf = vec![1u8; 4096];
    assert_eq!(
        fs.read_at(id, 16 * 4096, &mut buf, &mut budget()).unwrap(),
        4096
    );
    assert!(buf.iter().all(|&b| b == 0));
    let mut one = [0u8; 1];
    fs.read_at(id, 17 * 4096, &mut one, &mut budget()).unwrap();
    assert_eq!(one[0], content[16 * 4096]);
}

/// build.rs, `at_least_two` : `>=` changé en `<`, `&&` en `||`, `==` en
/// `!=` (un dernier nœud interne d'un seul enfant, ou un rééquilibrage
/// inutile). Noms de 243 octets : 16 par feuille, 14 clés internes (277
/// octets) par nœud. 225 noms : 15 feuilles, groupes 14 et 1 rééquilibrés
/// en 13 et 2 ; 241 noms : 16 feuilles, groupes 14 et 2 gardés. Trop
/// lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn build_never_leaves_a_lone_inner_child() {
    for (n, want) in [(225u32, [13u32, 2]), (241, [14, 2])] {
        let spec: Vec<(String, Vec<u8>)> = (0..n)
            .map(|i| {
                let mut name = format!("{i:03}");
                name.push_str(&"z".repeat(240));
                (format!("d/{name}"), vec![])
            })
            .collect();
        let spec_ref: Vec<(&str, &[u8])> = spec
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_slice()))
            .collect();
        let dev = image(&spec_ref, 512);
        let fs = Filesystem::mount(&dev).unwrap();
        let (id, _) = fs.resolve(b"d", &mut budget()).unwrap();
        let p = fs.node_pointer(id, &mut budget()).unwrap();
        let node = ardoise_format::ObjectNode::decode(dev.block(p.block).unwrap()).unwrap();
        let ardoise_format::NodeContent::Directory(Some(root)) = node.content else {
            panic!("dossier attendu");
        };
        assert_eq!(root.level, 2, "{n} noms");
        let (_, top) = ardoise_format::DirNode::decode(dev.block(root.block).unwrap()).unwrap();
        let ardoise_format::DirNode::Inner(children) = top else {
            panic!("nœud interne attendu");
        };
        let counts: Vec<u32> = children
            .iter()
            .map(|(_, c)| {
                ardoise_format::DirNode::decode(dev.block(c.block).unwrap())
                    .unwrap()
                    .0
                    .count
            })
            .collect();
        assert_eq!(counts, want, "{n} noms");
        let report = check(&fs, &CheckLimits::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.files, u64::from(n));
    }
}

/// build.rs, `balanced` : `<` changé en `<=` (le premier groupe prend une
/// étendue de trop). 254 étendues : deux feuilles pleines de 127 (la
/// mutation en ferait une de 128, refusée) ; 256 : 86, 85 et 85. Trop
/// lourd pour Miri.
#[test]
#[cfg_attr(miri, ignore)]
fn extent_leaves_are_balanced_to_one() {
    for (n, want) in [(254usize, vec![127u32, 127]), (256, vec![86, 85, 85])] {
        let content = bytes(3, n * 65536);
        let dev = image(&[("gros", &content)], 4400);
        let fs = Filesystem::mount(&dev).unwrap();
        let (id, _) = fs.resolve(b"gros", &mut budget()).unwrap();
        let p = fs.node_pointer(id, &mut budget()).unwrap();
        let node = ardoise_format::ObjectNode::decode(dev.block(p.block).unwrap()).unwrap();
        let ardoise_format::NodeContent::ExtentTree(root) = node.content else {
            panic!("arbre d'étendues attendu");
        };
        assert_eq!(root.level, 1, "{n} étendues");
        let (_, top) = ardoise_format::ExtentNode::decode(dev.block(root.block).unwrap()).unwrap();
        let ardoise_format::ExtentNode::Inner(children) = top else {
            panic!("nœud interne attendu");
        };
        let counts: Vec<u32> = children
            .iter()
            .map(|(_, c)| {
                ardoise_format::ExtentNode::decode(dev.block(c.block).unwrap())
                    .unwrap()
                    .0
                    .count
            })
            .collect();
        assert_eq!(counts, want, "{n} étendues");
    }
}
