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

use ardoise_core::{CheckLimits, Error, Filesystem, Secret, check};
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
    let report = check(&fs, &CheckLimits::default());
    assert!(
        report.errors.iter().any(|e| matches!(
            e,
            Error::Corrupted {
                reason: FormatError::OrphanObject,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
}

/// m4, sous des noms scellés : il faut la clé pour trouver le nom, et les
/// entrées rangées après la fautive se listent de nouveau.
#[test]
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
