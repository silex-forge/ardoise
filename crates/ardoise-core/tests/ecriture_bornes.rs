//! Les bornes de l'écrivain, une à une : ce que la campagne de mutations de
//! `write.rs` laissait passer. Petits volumes en mémoire.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use ardoise_core::{
    Budget, BuildOptions, Dir, Error, FsWriter, MAX_PATH_LEN, MemDevice, WriteOptions, build,
};
use ardoise_format::{BLOCK_SIZE, DomainKind, MAX_FILE_BLOCKS, OBJ_ROOT, ObjectKind};

const BLOCK: u64 = BLOCK_SIZE as u64;

fn budget() -> Budget {
    Budget::new(1 << 20)
}

fn volume(blocks: u64, reserved: Option<u64>) -> MemDevice {
    let mut dev = MemDevice::new(blocks);
    let opts = BuildOptions {
        total_blocks: blocks,
        uuid: [3; 16],
        time: 1_000,
        reserved_blocks: reserved,
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    dev
}

fn writer_with(blocks: u64, options: WriteOptions) -> FsWriter<MemDevice> {
    FsWriter::mount(volume(blocks, None), options).unwrap()
}

fn small(max_pending: u64) -> WriteOptions {
    WriteOptions {
        max_pending,
        ..WriteOptions::default()
    }
}

fn write(w: &mut FsWriter<MemDevice>, id: u64, block: u64, blocks: u64) -> Result<(), Error> {
    let data = vec![0xA5u8; usize::try_from(blocks * BLOCK).unwrap()];
    w.write_at(id, block * BLOCK, &data, &mut budget())
}

fn blocks_of(w: &FsWriter<MemDevice>, id: u64) -> u64 {
    w.stat(id, &mut budget()).unwrap().blocks
}

fn writer(blocks: u64) -> FsWriter<MemDevice> {
    writer_with(blocks, WriteOptions::default())
}

fn file(w: &mut FsWriter<MemDevice>, dir: u64, name: &[u8]) -> u64 {
    w.create(dir, name, ObjectKind::File, &mut budget())
        .unwrap()
}

fn dir(w: &mut FsWriter<MemDevice>, parent: u64, name: &[u8]) -> u64 {
    w.create(parent, name, ObjectKind::Directory, &mut budget())
        .unwrap()
}

#[test]
fn pending_is_true_for_an_object_alone_and_for_a_domain_alone() {
    let mut w = writer(64);
    assert!(!w.pending());
    // Un objet modifié, aucun domaine.
    file(&mut w, OBJ_ROOT, b"a");
    assert!(w.pending());
    w.sync().unwrap();
    assert!(!w.pending());
    // Un domaine modifié, aucun objet.
    let dom = w.create_domain(10, 1, 1, DomainKind::Data).unwrap();
    w.sync().unwrap();
    assert!(!w.pending());
    w.set_limit(dom, 11).unwrap();
    assert!(w.pending());
    w.sync().unwrap();
    assert!(!w.pending());
}

#[test]
fn a_path_may_be_as_long_as_the_bound_and_no_longer() {
    let w = writer(64);
    // Rien que des séparateurs : la racine, si la longueur passe.
    let longest = vec![b'/'; MAX_PATH_LEN];
    assert_eq!(
        w.resolve(&longest, &mut budget()),
        Ok((OBJ_ROOT, ObjectKind::Directory))
    );
    let too_long = vec![b'/'; MAX_PATH_LEN + 1];
    assert_eq!(w.resolve(&too_long, &mut budget()), Err(Error::InvalidName));
    let far_too_long = vec![b'/'; MAX_PATH_LEN + 2];
    assert_eq!(
        w.resolve(&far_too_long, &mut budget()),
        Err(Error::InvalidName)
    );
}

#[test]
fn a_pending_object_of_the_wrong_kind_is_refused_as_such() {
    let mut w = writer(64);
    // Ni l'un ni l'autre n'est validé : le volume ne les connaît pas, seul
    // l'écrivain peut dire leur genre.
    let d = dir(&mut w, OBJ_ROOT, b"d");
    let f = file(&mut w, OBJ_ROOT, b"f");
    w.write_at(f, 0, b"abc", &mut budget()).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(
        w.read_at(d, 0, &mut buf, &mut budget()),
        Err(Error::NotAFile)
    );
    assert_eq!(
        w.list(f, None, 10, &mut budget()).err(),
        Some(Error::NotADirectory)
    );
    assert_eq!(
        w.lookup(f, b"x", &mut budget()).err(),
        Some(Error::NotADirectory)
    );
    // Et le bon genre répond.
    assert_eq!(w.read_at(f, 0, &mut buf, &mut budget()), Ok(3));
    assert!(w.list(d, None, 10, &mut budget()).unwrap().is_empty());
}

#[test]
fn an_object_removed_but_not_yet_validated_is_already_gone() {
    let mut w = writer(64);
    let d = dir(&mut w, OBJ_ROOT, b"d");
    let f = file(&mut w, OBJ_ROOT, b"f");
    w.write_at(f, 0, b"abc", &mut budget()).unwrap();
    w.sync().unwrap();
    // Le volume validé les porte encore ; l'écrivain, lui, ne les voit plus.
    w.remove(OBJ_ROOT, b"d", &mut budget()).unwrap();
    w.remove(OBJ_ROOT, b"f", &mut budget()).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(
        w.read_at(f, 0, &mut buf, &mut budget()),
        Err(Error::NotFound)
    );
    assert_eq!(
        w.list(d, None, 10, &mut budget()).err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        w.lookup(d, b"x", &mut budget()).err(),
        Some(Error::NotFound)
    );
}

#[test]
fn a_file_may_have_as_many_blocks_as_the_format_counts_and_no_more() {
    let mut w = writer(64);
    let f = file(&mut w, OBJ_ROOT, b"f");
    let most = MAX_FILE_BLOCKS * BLOCK;
    assert_eq!(w.truncate(f, most, &mut budget()), Ok(()));
    assert_eq!(w.stat(f, &mut budget()).unwrap().size, most);
    assert_eq!(w.truncate(f, most + 1, &mut budget()), Err(Error::TooLarge));
    assert_eq!(
        w.truncate(f, most + 2 * BLOCK, &mut budget()),
        Err(Error::TooLarge)
    );
    assert_eq!(w.stat(f, &mut budget()).unwrap().size, most);
}

#[test]
fn a_pending_directory_lists_no_more_than_asked() {
    let mut w = writer(64);
    let d = dir(&mut w, OBJ_ROOT, b"d");
    for name in [b"a", b"b", b"c", b"d", b"e"] {
        file(&mut w, d, name);
    }
    let names = |w: &FsWriter<MemDevice>, after: Option<&[u8]>, max: usize| -> Vec<Vec<u8>> {
        w.list(d, after, max, &mut budget())
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    };
    assert_eq!(names(&w, None, 3), [b"a", b"b", b"c"]);
    assert_eq!(names(&w, None, 5).len(), 5);
    assert_eq!(names(&w, None, 9).len(), 5);
    assert_eq!(names(&w, Some(b"b"), 2), [b"c", b"d"]);
    assert_eq!(names(&w, Some(b"e"), 2).len(), 0);
    assert_eq!(names(&w, None, 0).len(), 0);
    // De même une fois validé, puis de nouveau modifié.
    w.sync().unwrap();
    file(&mut w, d, b"f");
    assert_eq!(names(&w, Some(b"c"), 2), [b"d", b"e"]);
    assert_eq!(names(&w, Some(b"c"), 3), [b"d", b"e", b"f"]);
}

#[test]
fn a_validated_object_taken_up_again_weighs_its_share_of_memory() {
    let mut w = writer(64);
    let a = file(&mut w, OBJ_ROOT, b"a");
    let b = file(&mut w, OBJ_ROOT, b"b");
    write(&mut w, a, 0, 1).unwrap();
    write(&mut w, b, 0, 1).unwrap();
    w.sync().unwrap();
    assert_eq!(w.pending_memory(), 0);
    // Le même bloc récrit dans l'un, puis dans l'autre : deux fois la
    // même mémoire, au compte près.
    write(&mut w, a, 0, 1).unwrap();
    let one = w.pending_memory();
    assert!(one > BLOCK && one < 2 * BLOCK, "{one}");
    write(&mut w, b, 0, 1).unwrap();
    assert_eq!(w.pending_memory(), 2 * one);
    w.sync().unwrap();
    assert_eq!(w.pending_memory(), 0);
}

#[test]
fn pending_memory_may_reach_its_bound_and_not_pass_it() {
    let story = |w: &mut FsWriter<MemDevice>| -> Result<(), Error> {
        let f = file(w, OBJ_ROOT, b"a");
        write(w, f, 0, 3)
    };
    let mut w = writer(64);
    story(&mut w).unwrap();
    let held = w.pending_memory();
    assert!(held > 3 * BLOCK);

    let mut exact = writer_with(64, small(held));
    assert_eq!(story(&mut exact), Ok(()));
    assert_eq!(exact.pending_memory(), held);
    let mut short = writer_with(64, small(held - 1));
    assert_eq!(story(&mut short), Err(Error::PendingLimit));
}

#[test]
fn taking_up_a_validated_object_counts_against_the_bound() {
    let prepared = || {
        let mut w = writer(64);
        let a = file(&mut w, OBJ_ROOT, b"a");
        let b = file(&mut w, OBJ_ROOT, b"b");
        write(&mut w, a, 0, 1).unwrap();
        w.sync().unwrap();
        (w.into_device(), a, b)
    };
    let (device, a, _) = prepared();
    let mut w = FsWriter::mount(device, WriteOptions::default()).unwrap();
    write(&mut w, a, 0, 1).unwrap();
    let held = w.pending_memory();

    // Un octet de moins que ce que pèse un objet de plus : `b`, vide, n'est
    // même pas chargé — bien que le vider ne lui ajoute rien.
    let (device, a, b) = prepared();
    let mut w = FsWriter::mount(device, small(held + 511)).unwrap();
    write(&mut w, a, 0, 1).unwrap();
    assert_eq!(w.truncate(b, 0, &mut budget()), Err(Error::PendingLimit));
    assert_eq!(w.pending_memory(), held);

    let (device, a, b) = prepared();
    let mut w = FsWriter::mount(device, small(held + 512)).unwrap();
    write(&mut w, a, 0, 1).unwrap();
    assert_eq!(w.truncate(b, 0, &mut budget()), Ok(()));
    assert_eq!(w.pending_memory(), held + 512);
}

#[test]
#[cfg_attr(miri, ignore = "trois validations de fichiers : trop long sous Miri")]
fn a_cut_on_an_extent_boundary_rereads_nothing() {
    let mut w = writer(128);
    // Dix-sept blocs : un granule entier, puis un bloc dans le suivant.
    let f = file(&mut w, OBJ_ROOT, b"f");
    write(&mut w, f, 0, 17).unwrap();
    // 5 000 octets : deux blocs, le second entamé.
    let g = file(&mut w, OBJ_ROOT, b"g");
    w.write_at(g, 0, &[7u8; 5000], &mut budget()).unwrap();
    w.sync().unwrap();

    // Couper à la frontière des deux étendues : la seconde tombe, rien
    // n'est relu ni récrit.
    w.truncate(f, 16 * BLOCK, &mut budget()).unwrap();
    assert!(w.pending_memory() < BLOCK, "{}", w.pending_memory());
    w.sync().unwrap();
    let mut all = vec![0u8; 17 * BLOCK_SIZE];
    assert_eq!(
        w.read_at(f, 0, &mut all, &mut budget()),
        Ok(16 * BLOCK_SIZE)
    );
    assert!(all[..16 * BLOCK_SIZE].iter().all(|&b| b == 0xA5));

    // Fixer la taille qu'il a déjà : rien non plus, même si le dernier
    // bloc est entamé.
    w.truncate(g, 5000, &mut budget()).unwrap();
    assert!(w.pending_memory() < BLOCK, "{}", w.pending_memory());
    // Alors qu'une coupe au milieu d'un bloc le récrit.
    w.truncate(g, 4500, &mut budget()).unwrap();
    assert!(w.pending_memory() > BLOCK);
    w.sync().unwrap();
    assert_eq!(w.read_at(g, 0, &mut all, &mut budget()), Ok(4500));
    assert!(all[..4500].iter().all(|&b| b == 7));
}

#[test]
fn a_write_does_not_reach_into_the_next_granule() {
    let mut w = writer(128);
    let f = file(&mut w, OBJ_ROOT, b"f");
    // Un seul bloc, le premier du deuxième granule.
    write(&mut w, f, 16, 1).unwrap();
    w.sync().unwrap();
    // Un octet dans le premier granule : un bloc neuf, pas dix-sept.
    w.write_at(f, 0, b"x", &mut budget()).unwrap();
    assert!(w.pending_memory() < 2 * BLOCK, "{}", w.pending_memory());
    w.sync().unwrap();
    let mut all = vec![0u8; 17 * BLOCK_SIZE];
    assert_eq!(
        w.read_at(f, 0, &mut all, &mut budget()),
        Ok(17 * BLOCK_SIZE)
    );
    assert_eq!(all[0], b'x');
    assert!(all[1..16 * BLOCK_SIZE].iter().all(|&b| b == 0));
    assert!(all[16 * BLOCK_SIZE..].iter().all(|&b| b == 0xA5));
}

/// Nom de 243 octets : son entrée de feuille en fait 254, une feuille en
/// porte seize au plus juste (4 064 octets), huit font la moitié exacte.
fn name(i: u32) -> Vec<u8> {
    let mut name = format!("{i:03}").into_bytes();
    name.resize(243, b'x');
    name
}

/// Blocs comptés d'un dossier d'une feuille (son nœud, la feuille), et de
/// deux (son nœud, deux feuilles, un nœud interne).
const ONE_LEAF: u64 = 2;
const TWO_LEAVES: u64 = 4;

#[test]
fn directory_leaves_merge_under_half_and_only_if_both_fit() {
    let mut w = writer(256);
    let d = dir(&mut w, OBJ_ROOT, b"d");
    for i in 1..=16 {
        file(&mut w, d, &name(i * 10));
    }
    // Seize entrées : la feuille est pleine au plus juste, pas coupée.
    assert_eq!(blocks_of(&w, d), ONE_LEAF);
    // La dix-septième la coupe : huit et neuf.
    file(&mut w, d, &name(170));
    assert_eq!(blocks_of(&w, d), TWO_LEAVES);
    // Huit et huit : la seconde est à la moitié exacte, pas dessous ; elle
    // reste, alors que les deux tiendraient ensemble.
    w.remove(d, &name(170), &mut budget()).unwrap();
    assert_eq!(blocks_of(&w, d), TWO_LEAVES);
    // Neuf et huit.
    file(&mut w, d, &name(15));
    assert_eq!(blocks_of(&w, d), TWO_LEAVES);
    // Neuf et sept : la seconde passe sous la moitié, et les seize entrées
    // tiennent au plus juste dans une feuille — une seule, non recoupée.
    w.remove(d, &name(160), &mut budget()).unwrap();
    assert_eq!(blocks_of(&w, d), ONE_LEAF);
    let listed = w.list(d, None, 100, &mut budget()).unwrap();
    assert_eq!(listed.len(), 16);
    assert!(listed.windows(2).all(|pair| pair[0].name < pair[1].name));
    w.sync().unwrap();
    assert_eq!(blocks_of(&w, d), ONE_LEAF);
    assert_eq!(w.list(d, None, 100, &mut budget()).unwrap().len(), 16);
}

/// Nom dont l'entrée de feuille fait `size` octets.
fn sized(prefix: &str, size: usize) -> Vec<u8> {
    let mut name = prefix.as_bytes().to_vec();
    name.resize(size - 11, b'y');
    name
}

#[test]
fn a_full_leaf_is_cut_at_the_first_name_past_half() {
    let mut w = writer(256);
    let d = dir(&mut w, OBJ_ROOT, b"d");
    // Quarante entrées de cent octets, puis une de deux cents, la
    // première dans l'ordre : 4 200 octets, à couper.
    for i in 0..40 {
        file(&mut w, d, &sized(&format!("m{i:02}"), 100));
    }
    assert_eq!(blocks_of(&w, d), ONE_LEAF);
    file(&mut w, d, &sized("a", 200));
    assert_eq!(blocks_of(&w, d), TWO_LEAVES);
    // Les vingt premières font 2 100 octets, la moitié exacte : elles ne
    // la passent pas, la coupe est après elles. La première feuille prend
    // donc encore dix-neuf entrées de cent octets (4 000), et la vingtième
    // la coupe.
    for i in 0..19 {
        file(&mut w, d, &sized(&format!("b{i:02}"), 100));
    }
    assert_eq!(blocks_of(&w, d), TWO_LEAVES);
    file(&mut w, d, &sized("b19", 100));
    assert_eq!(blocks_of(&w, d), 5);
    w.sync().unwrap();
    assert_eq!(w.list(d, None, 100, &mut budget()).unwrap().len(), 61);
}

#[test]
fn a_directory_moved_keeps_its_domain() {
    let mut w = writer(128);
    let dom = w.create_domain(50, 1, 1, DomainKind::Data).unwrap();
    // `x` a son domaine à lui ; son dossier et celui où il va sont du
    // domaine du système.
    let x = dir(&mut w, OBJ_ROOT, b"x");
    w.set_domain(x, dom, &mut budget()).unwrap();
    let e = dir(&mut w, OBJ_ROOT, b"e");
    let before: Vec<u64> = w.domains().iter().map(|domain| domain.usage).collect();
    assert!(before[dom as usize] > 0);
    w.rename((OBJ_ROOT, b"x"), (e, b"x"), false, &mut budget())
        .unwrap();
    // Un fichier prendrait le domaine d'arrivée ; un dossier garde le sien,
    // et ce qu'il compte reste compté au même endroit.
    let moved = w.stat(x, &mut budget()).unwrap();
    assert_eq!((moved.parent, moved.domain), (e, dom));
    let after: Vec<u64> = w.domains().iter().map(|domain| domain.usage).collect();
    assert_eq!(after[dom as usize], before[dom as usize]);
    w.sync().unwrap();
    assert_eq!(w.stat(x, &mut budget()).unwrap().domain, dom);
}

/// Volume de 256 blocs dont 100 réservés, un dossier `d` dans un domaine
/// d'utilisateur ; tout est validé. Rend l'écrivain, `d` et les blocs
/// libres au-dessus de la réserve.
fn reserved() -> (FsWriter<MemDevice>, u64, u64) {
    let mut w = FsWriter::mount(volume(256, Some(100)), WriteOptions::default()).unwrap();
    let dom = w.create_domain(200, 1, 1, DomainKind::Data).unwrap();
    let d = dir(&mut w, OBJ_ROOT, b"d");
    w.set_domain(d, dom, &mut budget()).unwrap();
    w.sync().unwrap();
    let sb = w.committed().superblock();
    assert_eq!(sb.reserved_blocks, 100);
    assert!(w.floor_blocks() < 60, "{}", w.floor_blocks());
    let open = sb.total_blocks - sb.reserved_blocks - sb.used_blocks;
    (w, d, open)
}

#[test]
#[cfg_attr(miri, ignore = "volume rempli puis validé : trop long sous Miri")]
fn the_reserve_closes_exactly_where_it_starts() {
    // Le système remplit le volume jusqu'à une vingtaine de blocs de la
    // réserve, et valide.
    let nearly = || {
        let (mut w, d, _) = reserved();
        let g = file(&mut w, OBJ_ROOT, b"g");
        write(&mut w, g, 0, 125).unwrap();
        w.sync().unwrap();
        let sb = w.committed().superblock();
        let open = sb.total_blocks - sb.reserved_blocks - sb.used_blocks;
        assert!((10..=30).contains(&open), "{open}");
        (w, d, open)
    };
    // Un premier fichier de `n` blocs dans un dossier vide demande à la
    // validation `n` blocs et trois autres : le nœud du dossier, sa
    // feuille, le nœud du fichier. Jusqu'au dernier bloc avant la réserve,
    // il passe ; un de plus, non.
    let (mut w, d, open) = nearly();
    let f = file(&mut w, d, b"f");
    assert_eq!(write(&mut w, f, 0, open - 3), Ok(()));
    w.sync().unwrap();

    let (mut w, d, open) = nearly();
    let f = file(&mut w, d, b"f");
    assert_eq!(write(&mut w, f, 0, open - 2), Err(Error::NoSpace));
}

#[test]
#[cfg_attr(miri, ignore = "volume rempli puis validé : trop long sous Miri")]
fn past_the_reserve_a_user_rewrites_but_does_not_grow() {
    let (mut w, d, open) = reserved();
    let f = file(&mut w, d, b"f");
    write(&mut w, f, 0, 1).unwrap();
    let h = file(&mut w, d, b"h");
    w.write_at(h, 0, &[1u8; 100], &mut budget()).unwrap();
    // Le système (domaine 0) entre dans la réserve, de dix blocs.
    let g = file(&mut w, OBJ_ROOT, b"g");
    write(&mut w, g, 0, open + 10).unwrap();

    // Récrire un bloc déjà en attente ne demande rien de plus : accepté.
    assert_eq!(write(&mut w, f, 0, 1), Ok(()));
    // Un bloc de plus : refusé.
    assert_eq!(write(&mut w, f, 1, 1), Err(Error::NoSpace));
    // Agrandir un fichier tenu dans son nœud l'en fait sortir : c'est
    // grandir, refusé de même — alors que le plancher est encore loin.
    assert_eq!(w.truncate(h, 1 << 20, &mut budget()), Err(Error::NoSpace));
    // Raccourcir, lui, passe.
    assert_eq!(w.truncate(h, 10, &mut budget()), Ok(()));
    w.sync().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "volume rempli puis validé : trop long sous Miri")]
fn a_domain_is_created_on_a_volume_full_to_the_floor() {
    let mut w = FsWriter::mount(volume(96, Some(0)), WriteOptions::default()).unwrap();
    let g = file(&mut w, OBJ_ROOT, b"g");
    w.sync().unwrap();
    // Bloc après bloc, jusqu'au refus : il ne reste que le plancher.
    let mut written = 0;
    while write(&mut w, g, written, 1).is_ok() {
        written += 1;
        assert!(written < 96);
    }
    assert!(written > 20, "{written}");
    // Un domaine de plus tient dans le bloc qu'a déjà la table : accepté,
    // la place est juste, pas dépassée.
    assert!(w.create_domain(5, 1, 1, DomainKind::Data).is_ok());
    // Jusqu'à ce que la table demande un bloc de plus : refusé, et le
    // domaine refusé n'existe pas.
    let mut refused = None;
    for i in 0..200 {
        if let Err(e) = w.create_domain(5, 2 + i, 1, DomainKind::Data) {
            refused = Some((e, w.domains().len()));
            break;
        }
    }
    let (error, domains) = refused.expect("la table des domaines ne grandit pas sans place");
    assert_eq!(error, Error::NoSpace);
    assert_eq!(w.domains().len(), domains);
    assert_eq!(
        w.create_domain(5, 999, 1, DomainKind::Data),
        Err(Error::NoSpace)
    );
    w.sync().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "trois cents validations de blocs : trop long sous Miri"
)]
fn loading_more_than_the_pending_bound_is_refused_as_such() {
    // Un fichier creux d'un bloc par granule : 1 400 étendues, 67 Kio une
    // fois chargées (48 octets chacune), dans un arbre d'une douzaine de
    // feuilles.
    let extents = 1400;
    let mut w = writer(4096);
    let f = file(&mut w, OBJ_ROOT, b"f");
    for i in 0..extents {
        write(&mut w, f, i * 16, 1).unwrap();
    }
    w.sync().unwrap();
    let device = w.into_device();

    // Borne ordinaire : il se charge, pour y écrire comme pour le
    // supprimer, en lisant chaque nœud de l'arbre une fois (0.20.0 ;
    // avant, une descente entière par étendue).
    let mut w = FsWriter::mount(device, WriteOptions::default()).unwrap();
    let mut work = budget();
    w.write_at(f, 0, b"x", &mut work).unwrap();
    assert!(work.used() < 40, "{}", work.used());
    w.discard().unwrap();
    w.remove(OBJ_ROOT, b"f", &mut budget()).unwrap();
    w.discard().unwrap();
    let device = w.into_device();

    // 64 Kio en attente au plus : ses étendues chargées n'y tiennent pas.
    let mut w = FsWriter::mount(device, small(16 * BLOCK)).unwrap();
    assert_eq!(
        w.write_at(f, 0, b"x", &mut budget()),
        Err(Error::PendingLimit)
    );
    // Avec moins de travail permis que la lecture de l'arbre, c'est le
    // travail qui manque : l'appelant peut reprendre avec plus.
    assert_eq!(
        w.write_at(f, 0, b"x", &mut Budget::new(4)),
        Err(Error::WorkLimit)
    );
    assert_eq!(
        w.remove(OBJ_ROOT, b"f", &mut Budget::new(4)),
        Err(Error::WorkLimit)
    );
    // Ce qui tient se fait toujours, et le fichier est intact.
    file(&mut w, OBJ_ROOT, b"petit");
    w.sync().unwrap();
    assert_eq!(
        w.stat(f, &mut budget()).unwrap().size,
        ((extents - 1) * 16 + 1) * BLOCK
    );
    // Le supprimer ne charge rien en mémoire : il passe sous la borne.
    w.remove(OBJ_ROOT, b"f", &mut budget()).unwrap();
    w.sync().unwrap();
}
