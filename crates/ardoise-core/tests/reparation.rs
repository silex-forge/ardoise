//! Suites des relectures de la 0.21.7 (m4, m5) et de la 0.21.8 (n3, n4) :
//! réparer hors ligne une entrée que la lecture refuse, la règle du
//! chiffrement au lecteur seul verrouillé, et ce qu'exige le lien d'un
//! dossier.
//!
//! Aucune clé ni phrase réelle : `common::chiffre`.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_core::{CheckLimits, Error, Filesystem, MemDevice, Secret, check};
use ardoise_format::{FormatError, NodeContent, OBJ_ROOT, ObjectKind};
use common::chiffre::*;
use common::forge::{forge_entries, forge_node};

fn corrupted<T: core::fmt::Debug>(r: Result<T, Error>, reason: FormatError) {
    assert!(
        matches!(&r, Err(Error::Corrupted { reason: found, .. }) if *found == reason),
        "attendu {reason:?} ; obtenu {r:?}"
    );
}

/// m4 : une entrée falsifiée (elle désigne l'objet d'un autre dossier) fait
/// refuser la suppression, le remplacement et la création sous ce nom.
/// `detach` retire l'entrée seule ; le nom resservira, l'objet désigné
/// n'est pas touché.
#[test]
fn a_refused_entry_is_detached_and_its_name_serves_again() {
    let mut dev = blank(512);
    let (a, other) = {
        let mut w = mount(dev, 3);
        let b = &mut budget();
        let a = w.create(OBJ_ROOT, b"a", ObjectKind::Directory, b).unwrap();
        put(&mut w, a, b"x", b"le fichier de a");
        let other = put(&mut w, OBJ_ROOT, b"ailleurs", b"reste intact");
        w.sync().unwrap();
        dev = w.into_device();
        (a, other)
    };
    forge_entries(&mut dev, a, |entries| entries[0].object = other);
    let mut w = mount(dev, 4);
    let b = &mut budget();
    corrupted(w.remove(a, b"x", b), FormatError::BadParent);
    corrupted(
        w.create(a, b"x", ObjectKind::File, b).map(|_| ()),
        FormatError::BadParent,
    );
    assert_eq!(w.detach(a, b"absent", b), Err(Error::NotFound));
    w.detach(a, b"x", b).unwrap();
    assert_eq!(w.lookup(a, b"x", b).map(|_| ()), Err(Error::NotFound));
    put(&mut w, a, b"x", b"refait");
    w.sync().unwrap();
    let fs = reopen(w);
    assert_eq!(read(&fs, other).unwrap(), b"reste intact");
    let (again, _) = fs.lookup(a, b"x", b).unwrap();
    assert_eq!(read(&fs, again).unwrap(), b"refait");
    // L'ancien fichier de `a`, que plus rien ne nomme, est dit par `check`.
    let orphans = |fs: &Filesystem<MemDevice>| -> Vec<u64> {
        check(fs, &CheckLimits::default())
            .errors
            .iter()
            .filter_map(|e| match e {
                Error::Corrupted {
                    object,
                    reason: FormatError::OrphanObject,
                    ..
                } => Some(*object),
                _ => None,
            })
            .collect()
    };
    let found = orphans(&fs);
    assert_eq!(found.len(), 1, "{found:?}");
    // Troisième relecture, m7 : l'orphelin se libère, sa place revient ;
    // un objet que son dossier nomme encore n'en est pas un.
    let used = fs.superblock().used_blocks;
    let mut w = mount(fs.into_device(), 5);
    assert_eq!(w.reclaim(again, b), Err(Error::Exists));
    assert_eq!(w.reclaim(other, b), Err(Error::Exists));
    assert_eq!(w.reclaim(a, b), Err(Error::Exists));
    w.reclaim(found[0], b).unwrap();
    assert_eq!(w.reclaim(found[0], b), Err(Error::NotFound));
    w.sync().unwrap();
    let fs = reopen(w);
    assert!(fs.superblock().used_blocks <= used);
    assert!(orphans(&fs).is_empty());
    assert_eq!(read(&fs, other).unwrap(), b"reste intact");
    assert_eq!(read(&fs, again).unwrap(), b"refait");
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
}

/// m7 : un **dossier** orphelin et tout ce qu'il contient, sous-dossiers
/// compris, sont libérés ; les comptes de son domaine reviennent à ce
/// qu'ils étaient.
#[test]
fn an_orphan_directory_is_reclaimed_with_all_it_holds() {
    let mut w = mount(blank(512), 3);
    let b = &mut budget();
    // Un premier arbre, retiré par les voies ordinaires : la table des
    // objets a pris sa taille, la mesure qui suit est juste.
    let top = w
        .create(OBJ_ROOT, b"arbre", ObjectKind::Directory, b)
        .unwrap();
    let sub = w.create(top, b"sous", ObjectKind::Directory, b).unwrap();
    w.create(sub, b"vide", ObjectKind::Directory, b).unwrap();
    for name in [b"a".as_slice(), b"b", b"c"] {
        put(&mut w, top, name, &[7; 9000]);
        put(&mut w, sub, name, b"petit");
    }
    w.sync().unwrap();
    let fs = reopen(w);
    let full = fs.superblock().used_blocks;
    let mut w = mount(fs.into_device(), 4);
    w.detach(OBJ_ROOT, b"arbre", b).unwrap();
    w.sync().unwrap();
    let fs = reopen(w);
    // Détaché : rien n'est rendu, `check` le dit.
    assert!(fs.superblock().used_blocks + 2 >= full);
    assert!(!check(&fs, &CheckLimits::default()).errors.is_empty());
    let mut w = mount(fs.into_device(), 5);
    // Un objet de l'arbre a encore son nom dans son dossier.
    assert_eq!(w.reclaim(sub, b), Err(Error::Exists));
    w.reclaim(top, b).unwrap();
    w.sync().unwrap();
    let fs = reopen(w);
    assert!(
        check(&fs, &CheckLimits::default()).errors.is_empty(),
        "{:?}",
        check(&fs, &CheckLimits::default()).errors
    );
    // Les trois fichiers de 9 000 octets (3 blocs chacun) sont rendus.
    assert!(fs.superblock().used_blocks + 9 <= full);
    assert_eq!(
        fs.lookup(OBJ_ROOT, b"arbre", b).map(|_| ()),
        Err(Error::NotFound)
    );
}

/// m4, sous des noms scellés : il faut la clé pour trouver le nom, et les
/// entrées rangées après la fautive se listent de nouveau.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_refused_entry_under_sealed_names_is_detached_with_the_key() {
    let mut v = activated();
    let x = put(&mut v.w, v.prive, b"x", b"secret");
    for name in [b"a".as_slice(), b"b", b"c", b"d"] {
        put(&mut v.w, v.prive, name, b"voisin");
    }
    v.w.sync().unwrap();
    let mut dev = v.w.into_device();
    forge_node(&mut dev, x, |n| {
        n.object_nonce = None;
        n.size = 4;
        n.content = NodeContent::Inline(b"faux".to_vec());
    });
    let mut w = mount(dev, 9);
    assert_eq!(w.detach(v.prive, b"x", &mut budget()), Err(Error::Locked));
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    corrupted(
        w.list(v.prive, None, 16, &mut budget()).map(|_| ()),
        FormatError::CipherMismatch,
    );
    w.detach(v.prive, b"x", &mut budget()).unwrap();
    let mut names: Vec<_> = w
        .list(v.prive, None, 16, &mut budget())
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        [b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()]
    );
}

/// m5 : le lecteur seul, **verrouillé**, refuse lui aussi le contenu en
/// clair d'un fichier d'un domaine qui chiffre (falsifié hors ligne), même
/// tenu par un dossier aux noms clairs, où la recherche du nom ne l'arrête
/// pas.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_locked_reader_refuses_a_clear_file_of_an_encrypting_domain() {
    let mut v = activated();
    let b = &mut budget();
    let domain = v.w.stat(v.prive, b).unwrap().domain;
    // Un dossier entré plein dans le domaine chiffré garde ses noms clairs.
    let full =
        v.w.create(OBJ_ROOT, b"plein", ObjectKind::Directory, b)
            .unwrap();
    v.w.create(full, b"dedans", ObjectKind::Directory, b)
        .unwrap();
    v.w.move_to_domain(full, domain, b).unwrap();
    assert!(!v.w.sealed(full, b).unwrap());
    let f = put(&mut v.w, full, b"f", b"scelle sous la cle du domaine");
    assert!(v.w.sealed(f, b).unwrap());
    v.w.sync().unwrap();
    let mut dev = v.w.into_device();
    forge_node(&mut dev, f, |n| {
        n.object_nonce = None;
        n.size = 6;
        n.content = NodeContent::Inline(b"injecte".to_vec().split_off(1));
    });
    let fs = Filesystem::mount(dev).unwrap();
    assert_eq!(fs.lookup(full, b"f", b).unwrap().0, f);
    corrupted(read(&fs, f), FormatError::CipherMismatch);
}

/// Relecture de la 0.21.8, n3 — ne se reproduit pas : lier un dossier se
/// fie à la taille de son nœud, mais un nœud de dossier dit vide (taille
/// nulle) qui garde son arbre d'entrées n'est pas un nœud valide. Le format
/// le refuse (`BadSize`, même règle à la lecture et à l'écriture) : il
/// n'atteint jamais `bind_names`.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_directory_node_said_empty_that_keeps_its_entries_is_no_node() {
    let mut v = activated();
    put(&mut v.w, v.prive, b"x", b"secret");
    v.w.sync().unwrap();
    let dev = v.w.into_device();
    let mut n = common::forge::node(&dev, v.prive);
    assert!(matches!(n.content, NodeContent::Directory(Some(_))));
    n.size = 0;
    assert_eq!(n.validate(), Err(FormatError::BadSize));
    assert_eq!(n.encode().map(|_| ()), Err(FormatError::BadSize));
}

/// n4 : un nom vide ne lie rien, et le dit (`InvalidName`, pas une erreur
/// interne).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_empty_label_binds_nothing() {
    let mut v = activated();
    let b = &mut budget();
    assert_eq!(v.w.bind_names(v.prive, b"", b), Err(Error::InvalidName));
    assert_eq!(
        v.w.names_bound(v.prive, b"", b).map(|_| ()),
        Err(Error::InvalidName)
    );
    assert_eq!(v.w.owner_id(b"").map(|_| ()), Err(Error::InvalidName));
    // Deux noms, deux propriétaires ; jamais zéro.
    let (a, c) = (
        v.w.owner_id(b"reseau").unwrap(),
        v.w.owner_id(b"reglages").unwrap(),
    );
    assert!(a != 0 && c != 0 && a != c);
}

/// Le volume de m5 : un fichier scellé `f` d'un domaine qui chiffre, tenu
/// par un dossier aux noms clairs (`plein`, entré plein dans le domaine),
/// et un fichier en clair du système. Rend l'image, `plein` et `f`.
fn clear_names_over_a_sealed_file() -> (MemDevice, u64, u64) {
    let mut v = activated();
    let b = &mut budget();
    let domain = v.w.stat(v.prive, b).unwrap().domain;
    let full =
        v.w.create(OBJ_ROOT, b"plein", ObjectKind::Directory, b)
            .unwrap();
    v.w.create(full, b"dedans", ObjectKind::Directory, b)
        .unwrap();
    v.w.move_to_domain(full, domain, b).unwrap();
    let f = put(&mut v.w, full, b"f", b"scelle sous la cle du domaine");
    put(&mut v.w, OBJ_ROOT, b"clair", b"lisible sans cle");
    v.w.sync().unwrap();
    (v.w.into_device(), full, f)
}

fn inject(dev: &mut MemDevice, f: u64) {
    forge_node(dev, f, |n| {
        n.object_nonce = None;
        n.size = 6;
        n.content = NodeContent::Inline(b"injecte".to_vec().split_off(1));
    });
}

/// Troisième relecture, m6 : verrouillé, un fichier sans nonce dont le
/// domaine **n'est pas dans la table** n'est pas « en clair » pour autant :
/// refusé, jamais rendu.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_locked_reader_refuses_a_clear_file_of_an_unknown_domain() {
    let (mut dev, _, f) = clear_names_over_a_sealed_file();
    inject(&mut dev, f);
    forge_node(&mut dev, f, |n| n.domain = 31_000);
    let fs = Filesystem::mount(dev).unwrap();
    let mut out = [0u8; 16];
    let r = fs.read_at(f, 0, &mut out, &mut budget());
    assert!(matches!(r, Err(Error::Corrupted { .. })), "{r:?}");
    assert_eq!(out, [0u8; 16]);
}

/// m6 : la table des domaines rendue illisible hors ligne. Le lecteur
/// verrouillé rend l'erreur, pas le contenu injecté ; rien n'est écrit dans
/// le tampon de l'appelant.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_locked_reader_gives_the_error_of_an_unreadable_domain_table_not_the_content() {
    let (mut dev, _, f) = clear_names_over_a_sealed_file();
    inject(&mut dev, f);
    forge_node(&mut dev, ardoise_format::OBJ_DOMAINS, |n| {
        let NodeContent::Inline(data) = &mut n.content else {
            panic!("table en ligne attendue");
        };
        // Un genre de domaine qui n'existe pas, partout.
        for b in data.iter_mut() {
            *b = 0xEE;
        }
    });
    let fs = Filesystem::mount(dev).unwrap();
    let mut out = [0u8; 16];
    let r = fs.read_at(f, 0, &mut out, &mut budget());
    assert!(matches!(r, Err(Error::Corrupted { .. })), "{r:?}");
    assert_eq!(out, [0u8; 16]);
}

/// m6 : ce que le lecteur verrouillé relit de la table est débité du budget
/// de l'appelant (correctif de `2af6cbe`), et **peu** : un enregistrement,
/// pas la table, à chaque lecture. Un budget trop court d'une unité rend
/// `WorkLimit`, jamais le contenu ; le coût ne dépend pas du morceau lu.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_locked_reader_charges_its_look_at_the_domain_table_and_little() {
    let (dev, _, _) = clear_names_over_a_sealed_file();
    let fs = Filesystem::mount(dev).unwrap();
    let (clear, _) = fs.lookup(OBJ_ROOT, b"clair", &mut budget()).unwrap();
    let cost = |offset: u64| {
        let mut b = ardoise_core::Budget::new(1 << 16);
        let mut out = [0u8; 4];
        fs.read_at(clear, offset, &mut out, &mut b).unwrap();
        (1 << 16) - b.remaining()
    };
    let whole = cost(0);
    assert_eq!(cost(4), whole);
    // Le nœud du fichier, celui de la table, et de quoi lire l'un et
    // l'autre : une poignée d'unités, quelle que soit la taille de la table.
    assert!(whole <= 8, "{whole} unités");
    let mut out = [0u8; 4];
    let mut short = ardoise_core::Budget::new(whole - 1);
    assert_eq!(
        fs.read_at(clear, 0, &mut out, &mut short),
        Err(Error::WorkLimit)
    );
    assert_eq!(out, [0u8; 4]);
}
