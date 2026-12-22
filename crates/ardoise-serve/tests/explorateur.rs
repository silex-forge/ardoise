//! Les demandes 7 et 8 de l'explorateur (0.21.0) : suppression d'un arbre
//! d'un seul coup, et numéro de version d'un dossier.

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

use ardoise_core::WriteOptions;
use ardoise_proto::{Client, OpenFlags, Status, TREE_PREFIX};
use common::*;

fn put(c: &mut Client<Loop>, path: &[u8], data: &[u8]) {
    let h = c.open(path, NEW).unwrap().handle;
    if !data.is_empty() {
        c.write(h, 0, data).unwrap();
    }
    c.close(h).unwrap();
}

/// Un arbre : `a/` avec des fichiers, des dossiers emboîtés et un dossier
/// de `n` fichiers.
fn grow(c: &mut Client<Loop>, n: usize) {
    for dir in [&b"a"[..], b"a/b", b"a/b/c", b"a/vide", b"a/beaucoup"] {
        c.make_dir(dir).unwrap();
    }
    put(c, b"a/un.txt", b"un");
    put(c, b"a/b/deux.txt", &[2; 5000]);
    put(c, b"a/b/c/trois.txt", b"trois");
    for i in 0..n {
        put(c, format!("a/beaucoup/f{i}").as_bytes(), &[1; 100]);
    }
}

#[test]
fn a_tree_goes_at_once_and_its_space_comes_back() {
    let server = world();
    let mut c = client(&server, 1);
    c.sync().unwrap();
    let before = c.space().unwrap();
    let n = if cfg!(miri) { 3 } else { 120 };
    grow(&mut c, n);
    c.sync().unwrap();
    let full = c.space().unwrap();
    assert!(full.free < before.free);
    c.remove_tree(b"a").unwrap();
    // Plus rien, ni sous son nom ni sous un nom tu.
    assert!(!names(&mut c, b"").iter().any(|n| n == "a"));
    assert!(names(&mut c, b"").iter().all(|n| !n.starts_with(".~sfs")));
    refused(c.stat_path(b"a/un.txt"), Status::NotFound);
    c.sync().unwrap();
    // Tout revient, sauf les quelques blocs de la table des objets qui a
    // grandi pour les identifiants pris (elle ne rapetisse pas).
    let after = c.space().unwrap();
    let taken = before.free - full.free;
    assert!(
        before.free - after.free <= 8 * 4096,
        "{before:?} → {after:?}"
    );
    assert!(after.free - full.free >= taken - 8 * 4096);
    // Un fichier se supprime simplement ; un absent est refusé.
    put(&mut c, b"seul.txt", b"x");
    c.remove_tree(b"seul.txt").unwrap();
    refused(c.remove_tree(b"seul.txt"), Status::NotFound);
    // En lecture seule : refusé, sans effet.
    let mut lecteur = client(&server, 3);
    refused(lecteur.remove_tree(b"docs"), Status::Denied);
    assert_eq!(names(&mut c, b"docs"), ["a.txt"]);
}

#[test]
fn a_tree_left_half_emptied_is_finished_at_the_next_listing() {
    let server = world();
    let mut c = client(&server, 1);
    c.sync().unwrap();
    let before = c.space().unwrap();
    // Ce qu'une coupure en plein vidage laisse : un dossier au nom tu,
    // encore plein.
    let grave = [TREE_PREFIX, b"00000000000000ff"].concat();
    c.make_dir(&grave).unwrap();
    let len = if cfg!(miri) { 300 } else { 9000 };
    put(&mut c, &[&grave[..], b"/reste.txt"].concat(), &vec![3; len]);
    c.make_dir(&[&grave[..], b"/sous"].concat()).unwrap();
    put(&mut c, &[&grave[..], b"/sous/x"].concat(), b"x");
    c.sync().unwrap();
    // Tu au listage, et vidé par lui.
    assert!(!names(&mut c, b"").iter().any(|n| n.starts_with(".~sfs")));
    refused(c.stat_path(&grave), Status::NotFound);
    c.sync().unwrap();
    assert_eq!(c.space().unwrap().free, before.free);
}

#[test]
fn a_dir_number_changes_with_its_entries_only() {
    let server = world();
    let mut c = client(&server, 1);
    c.make_dir(b"x").unwrap();
    let root = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let docs = c.open(b"docs", OpenFlags::DIRECTORY).unwrap().handle;
    let x = c.open(b"x", OpenFlags::DIRECTORY).unwrap().handle;
    let v = |c: &mut Client<Loop>| {
        (
            c.version(root).unwrap(),
            c.version(docs).unwrap(),
            c.version(x).unwrap(),
        )
    };
    let v0 = v(&mut c);
    assert_eq!(v(&mut c), v0, "rien n'a changé");
    // Créer dans `docs` : seul `docs` change.
    put(&mut c, b"docs/neuf.txt", b"n");
    let v1 = v(&mut c);
    assert_ne!(v1.1, v0.1);
    assert_eq!((v1.0, v1.2), (v0.0, v0.2));
    // Écrire un fichier change son dossier (taille et date à relire).
    let h = c.open(b"docs/a.txt", RW).unwrap().handle;
    c.write(h, 0, b"plus long").unwrap();
    c.close(h).unwrap();
    let v2 = v(&mut c);
    assert_ne!(v2.1, v1.1);
    // Déplacer change les deux dossiers ; un autre client le voit aussi.
    c.rename(b"docs/neuf.txt", b"x/neuf.txt", false).unwrap();
    let v3 = v(&mut c);
    assert!(v3.1 != v2.1 && v3.2 != v2.2 && v3.0 == v2.0);
    c.remove(b"x/neuf.txt").unwrap();
    assert_ne!(v(&mut c).2, v3.2);
    // Une lecture ne change rien.
    let before = v(&mut c);
    let _ = names(&mut c, b"docs");
    let _ = content(&mut c, b"docs/a.txt");
    assert_eq!(v(&mut c), before);
    // Un fichier n'a pas de numéro.
    let f = c.open(b"docs/a.txt", OpenFlags::READ).unwrap().handle;
    refused(c.version(f), Status::NotADirectory);
}

#[test]
fn the_tree_and_the_numbers_also_work_on_a_tight_pending_bound() {
    // Une mémoire en attente minuscule : le vidage valide en route.
    let options = WriteOptions {
        max_pending: 64 << 10,
        ..WriteOptions::default()
    };
    let server = volume(SPEC, 1024, options);
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    // Sous Miri, moins de fichiers : la borne ne s'atteint plus, seul le
    // chemin du vidage est vérifié ; hors Miri, elle l'est plusieurs fois.
    let n = if cfg!(miri) { 4 } else { 300 };
    grow(&mut c, n);
    let root = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let before = c.version(root).unwrap();
    c.remove_tree(b"a").unwrap();
    assert_ne!(c.version(root).unwrap(), before);
    refused(c.stat_path(b"a"), Status::NotFound);
    c.sync().unwrap();
}
