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
use ardoise_serve::{GRAVES_MAX, GRAVES_PER_ORIGIN};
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
    // Ce qu'une coupure en plein vidage laisse : un dossier au nom tu,
    // encore plein. Il est sur le disque dès le montage : un client ne
    // peut plus créer ce nom (relecture de la 0.22.0, M2).
    let len = if cfg!(miri) { 300 } else { 9000 };
    let rest = vec![3; len];
    let grave = [TREE_PREFIX, b"00000000000000ff"].concat();
    let grave = std::str::from_utf8(&grave).unwrap();
    let clean = served(SPEC);
    let before = client(&clean, 1).space().unwrap();
    let mut spec = SPEC.to_vec();
    let (file, sub) = (
        format!("home/{grave}/reste.txt"),
        format!("home/{grave}/sous/x"),
    );
    spec.push((&file, &rest));
    spec.push((&sub, b"x"));
    let server = served(&spec);
    let mut c = client(&server, 1);
    let full = c.space().unwrap();
    assert!(full.used > before.used && full.free < before.free);
    // Tu au listage, et vidé à sa suite.
    assert!(!names(&mut c, b"").iter().any(|n| n.starts_with(".~sfs")));
    refused(c.stat_path(grave.as_bytes()), Status::NotFound);
    c.sync().unwrap();
    assert_eq!(server.borrow().pending_trees(), 0);
    let after = c.space().unwrap();
    assert_eq!((after.used, after.free), (before.used, before.free));
}

/// Le volume d'essai de `world`, construit sur `spec`.
fn served(spec: &[(&str, &[u8])]) -> Shared {
    served_on(spec, 1024)
}

fn served_on(spec: &[(&str, &[u8])], blocks: u64) -> Shared {
    let server = volume(spec, blocks, ardoise_core::WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        s.grant(1, b"home", true).unwrap();
        s.grant(2, b"autre", true).unwrap();
        s.grant(3, b"home", false).unwrap();
    }
    server
}

/// Relecture de la 0.22.0, M2 : les noms des arbres en cours de vidage
/// sont au service seul. Un client ne peut ni en créer un (dossier,
/// fichier, cible d'un renommage, à n'importe quel niveau du chemin), ni
/// passer par l'un d'eux : ce qu'il y chercherait est tu.
#[test]
fn no_client_path_goes_through_a_reserved_tree_name() {
    let server = world();
    let mut c = client(&server, 1);
    c.make_dir(b"p").unwrap();
    let hidden = [TREE_PREFIX, b"0000000000000007"].concat();
    let under = |tail: &[u8]| [&hidden[..], tail].concat();
    let inside = [b"p/".as_slice(), &hidden].concat();
    for made in [
        hidden.clone(),
        inside.clone(),
        under(b"/sous"),
        under(b"-01"),
    ] {
        refused(c.make_dir(&made), Status::InvalidName);
        refused(c.open(&made, NEW), Status::InvalidName);
        refused(c.rename(b"p", &made, false), Status::InvalidName);
        refused(c.rename(b"docs/a.txt", &made, true), Status::InvalidName);
    }
    for sought in [hidden.clone(), inside, under(b"/sous")] {
        refused(c.stat_path(&sought), Status::NotFound);
        refused(c.open(&sought, OpenFlags::DIRECTORY), Status::NotFound);
        refused(c.open(&sought, RW), Status::NotFound);
        refused(c.remove(&sought), Status::NotFound);
        refused(c.remove_tree(&sought), Status::NotFound);
        refused(c.rename(&sought, b"x", false), Status::NotFound);
    }
    // Rien n'a été créé, et le nom d'à côté (sans le tiret) reste libre.
    assert_eq!(names(&mut c, b""), ["docs", "lisezmoi.txt", "p"]);
    assert_eq!(names(&mut c, b"p"), [""; 0]);
    c.make_dir(b".~sfsx").unwrap();
}

/// Le piège de la relecture de la 0.22.0 (M2) : un client qui voudrait
/// occuper d'avance les noms tus du pied d'un arbre profond n'y parvient
/// pas, et l'arbre se vide.
#[test]
#[cfg_attr(
    miri,
    ignore = "quarante niveaux à créer puis à vider : hors du plafond de Miri (joué en entier hors Miri)"
)]
fn a_client_cannot_take_the_hidden_names_of_a_deep_tree() {
    let server = world();
    let mut c = client(&server, 1);
    c.make_dir(b"p").unwrap();
    c.sync().unwrap();
    let before = c.space().unwrap();
    let mut path = String::from("p/!");
    c.make_dir(path.as_bytes()).unwrap();
    for _ in 0..40 {
        path.push_str("/d");
        c.make_dir(path.as_bytes()).unwrap();
    }
    put(&mut c, format!("{path}/f").as_bytes(), &[1; 5000]);
    for n in 1..80u64 {
        refused(
            c.make_dir(format!("p/.~sfs-{n:016x}").as_bytes()),
            Status::InvalidName,
        );
    }
    c.sync().unwrap();
    c.remove_tree(b"p/!").unwrap();
    for _ in 0..8 {
        c.sync().unwrap();
    }
    assert_eq!(server.borrow().pending_trees(), 0);
    let after = c.space().unwrap();
    // La table des objets a grandi de quelques blocs avec les numéros
    // donnés : c'est la place comptée au compte qui revient toute.
    assert!(
        after.used == before.used && before.free - after.free <= 8 * 4096,
        "{before:?} → {after:?}"
    );
}

/// Relecture de la 0.22.0, m3 : la file des arbres à vider est partagée
/// par origine. Un appelant qui supprime plus d'arbres que sa part n'en
/// fait retenir que [`GRAVES_PER_ORIGIN`] : les autres attendent, tus, le
/// prochain listage de leur dossier ; l'arbre d'un autre appelant trouve
/// sa place ; et les arbres avancent chacun à leur tour.
#[test]
#[cfg_attr(
    miri,
    ignore = "plus de mille fichiers : le chemin du vidage est couvert ailleurs"
)]
fn a_caller_keeps_only_its_share_of_the_pending_trees() {
    let parts = 4;
    let files = parts * ardoise_serve::TREE_STEPS;
    let mine = GRAVES_PER_ORIGIN + 2;
    let mut paths = Vec::new();
    for tree in 0..mine {
        for f in 0..files {
            paths.push(format!("home/t{tree}/f{f}"));
        }
    }
    for f in 0..files {
        paths.push(format!("autre/u/f{f}"));
    }
    let mut spec = SPEC.to_vec();
    spec.extend(paths.iter().map(|p| (p.as_str(), b"x".as_slice())));
    let server = served_on(&spec, 4096);
    let clean = served_on(SPEC, 4096);
    let (mut c, mut other) = (client(&server, 1), client(&server, 2));
    for tree in 0..mine {
        c.remove_tree(format!("t{tree}").as_bytes()).unwrap();
    }
    // Chaque demande a fait une part ; aucun arbre n'est fini (quatre
    // parts chacun, six demandes, un tour pour chacun).
    assert_eq!(server.borrow().pending_trees(), GRAVES_PER_ORIGIN);
    // L'arbre d'un autre appelant est retenu lui aussi.
    other.remove_tree(b"u").unwrap();
    assert_eq!(server.borrow().pending_trees(), GRAVES_PER_ORIGIN + 1);
    // Tout finit par être vidé : les arbres retenus au fil des demandes,
    // les deux autres dès qu'un listage de leur dossier les retrouve.
    for _ in 0..4 * parts * (mine + 1) {
        let _ = names(&mut c, b"");
    }
    assert_eq!(server.borrow().pending_trees(), 0);
    c.sync().unwrap();
    for (caller, client) in [(1, &mut c), (2, &mut other)] {
        assert_eq!(
            client.space().unwrap().used,
            clean_used(&clean, caller),
            "appelant {caller}"
        );
    }
    const { assert!(GRAVES_PER_ORIGIN * (ardoise_serve::GRANTS_MAX + 1) == GRAVES_MAX) };
}

/// Relecture de la 0.22.0, m3 : les arbres avancent chacun à son tour. Un
/// petit arbre supprimé après un gros n'attend pas la fin du gros.
#[test]
#[cfg_attr(
    miri,
    ignore = "trois cents fichiers : le chemin du vidage est couvert ailleurs"
)]
fn a_small_tree_does_not_wait_for_a_big_one() {
    let files = 5 * ardoise_serve::TREE_STEPS;
    let mut paths: Vec<String> = (0..files).map(|f| format!("home/gros/f{f}")).collect();
    paths.extend((0..10).map(|f| format!("home/petit/f{f}")));
    let mut spec = SPEC.to_vec();
    spec.extend(paths.iter().map(|p| (p.as_str(), b"x".as_slice())));
    let server = served_on(&spec, 2048);
    let mut c = client(&server, 1);
    c.remove_tree(b"gros").unwrap();
    c.remove_tree(b"petit").unwrap();
    assert_eq!(server.borrow().pending_trees(), 2);
    // La demande suivante fait la part du petit, qui y tient tout entier.
    refused(c.stat_path(b"petit"), Status::NotFound);
    assert_eq!(server.borrow().pending_trees(), 1);
    // Le gros, lui, n'a eu que deux parts sur six.
    c.sync().unwrap();
    let partly = c.space().unwrap();
    let clean = served_on(SPEC, 2048);
    assert!(partly.used > clean_used(&clean, 1), "{partly:?}");
}

fn clean_used(clean: &Shared, caller: u64) -> u64 {
    client(clean, caller).space().unwrap().used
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

/// Constat A11 de l'audit du 2026-12-24 : un seul `RemoveTree` vidait tout
/// un arbre, et tenait le service pendant tout ce temps. Une demande ne
/// fait plus qu'une part bornée du vidage ([`ardoise_serve::TREE_STEPS`]
/// pas) : le dossier disparaît tout de suite, entier, pour les clients ; sa
/// place revient par parts, à chaque demande servie ensuite.
/// Un arbre plus profond qu'une part : le vidage, qui repart du haut à
/// chaque part, n'atteignait jamais une feuille et ne finissait pas. Un
/// dossier trop profond est remonté au pied de l'arbre supprimé : chaque
/// part avance.
#[test]
#[cfg_attr(
    miri,
    ignore = "un arbre plus profond qu'une part, vidé part après part : hors de portée de Miri"
)]
fn a_tree_deeper_than_one_part_is_emptied_all_the_same() {
    let server = world();
    let mut c = client(&server, 1);
    c.sync().unwrap();
    let before = c.space().unwrap();
    // Cent dix niveaux (la part est de 64 pas), un fichier au fond et un à
    // mi-hauteur.
    let depth = ardoise_serve::TREE_STEPS + 46;
    let mut path = String::from("p");
    c.make_dir(path.as_bytes()).unwrap();
    for level in 1..depth {
        path.push_str("/d");
        c.make_dir(path.as_bytes()).unwrap();
        if level == depth / 2 {
            put(&mut c, format!("{path}/m").as_bytes(), b"milieu");
        }
    }
    assert!(path.len() < 250, "{}", path.len());
    put(&mut c, format!("{path}/f").as_bytes(), b"fond");
    c.sync().unwrap();
    assert!(c.space().unwrap().used > before.used);

    c.remove_tree(b"p").unwrap();
    let mut requests = 0;
    loop {
        c.sync().unwrap();
        requests += 1;
        let now = c.space().unwrap();
        // La table des objets a grandi de quelques blocs avec les numéros
        // donnés : c'est la place comptée au compte qui revient toute.
        if now.used == before.used && before.free - now.free <= 8 * 4096 {
            break;
        }
        assert!(
            requests < 16,
            "le vidage n'avance pas : {before:?} → {now:?}"
        );
    }
    assert!(names(&mut c, b"").iter().all(|n| !n.starts_with(".~sfs")));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "deux cents fichiers : le chemin du vidage est couvert ailleurs"
)]
fn one_request_empties_only_a_bounded_part_of_a_tree() {
    let server = world();
    let mut c = client(&server, 1);
    c.sync().unwrap();
    let before = c.space().unwrap();
    c.make_dir(b"gros").unwrap();
    let files = 3 * ardoise_serve::TREE_STEPS;
    for i in 0..files {
        put(&mut c, format!("gros/f{i}").as_bytes(), &[7; 5000]);
    }
    c.sync().unwrap();
    let full = c.space().unwrap();
    let taken = before.free - full.free;
    assert!(taken > (files as u64) * 4096);

    c.remove_tree(b"gros").unwrap();
    // Disparu pour les clients dès la réponse.
    refused(c.stat_path(b"gros"), Status::NotFound);
    // Mais une part seulement est vidée : au plus deux parts après deux
    // demandes, sur plus de trois.
    c.sync().unwrap();
    let partly = c.space().unwrap();
    assert!(
        before.free - partly.free > taken / 4,
        "{before:?} → {partly:?} : tout est revenu en une demande"
    );
    // Le reste suit, une part par demande servie, sans rien lister.
    let mut requests = 0;
    loop {
        c.sync().unwrap();
        requests += 1;
        let now = c.space().unwrap();
        if before.free - now.free <= 8 * 4096 {
            break;
        }
        assert!(requests < 64, "{now:?}");
    }
    assert!(names(&mut c, b"").iter().all(|n| !n.starts_with(".~sfs")));
    // Un autre client n'attend pas la fin : ses demandes passent entre les
    // parts (rien ici ne peut le mesurer en temps ; c'est la borne par
    // demande qui le dit).
}

/// Seconde relecture, n2 : un **fichier** qu'un volume d'avant la 0.22.0
/// porte sous un nom réservé reste à son propriétaire. Les noms tus ne
/// sont que des dossiers : ce fichier se liste, se lit, se renomme et se
/// supprime ; en faire un neuf reste refusé, et un dossier de ce nom
/// reste tu.
#[test]
fn a_file_from_before_under_a_reserved_name_is_still_its_owners() {
    let server = served(&[
        ("home/d/.~sfs-note", b"x"),
        ("home/d/.~sfs-autre", b"y"),
        ("home/e/.~sfs-note/x", b"z"),
        ("autre/x", b"x"),
    ]);
    let mut c = client(&server, 1);
    assert_eq!(names(&mut c, b"d"), [".~sfs-autre", ".~sfs-note"]);
    assert_eq!(c.stat_path(b"d/.~sfs-note").unwrap().size, 1);
    let open = c.open(b"d/.~sfs-note", OpenFlags::READ).unwrap();
    c.close(open.handle).unwrap();
    refused(c.open(b"d/.~sfs-note", NEW), Status::InvalidName);
    refused(
        c.rename(b"d/.~sfs-note", b"d/.~sfs-neuf", false),
        Status::InvalidName,
    );
    refused(c.stat_path(b"d/.~sfs-note/sous"), Status::NotFound);
    c.rename(b"d/.~sfs-note", b"d/note", false).unwrap();
    c.remove(b"d/.~sfs-autre").unwrap();
    assert_eq!(names(&mut c, b"d"), ["note"]);
    c.remove(b"d/note").unwrap();
    c.remove(b"d").unwrap();
    refused(c.stat_path(b"e/.~sfs-note"), Status::NotFound);
    refused(c.remove_tree(b"e/.~sfs-note"), Status::NotFound);
    refused(c.stat_path(b"e/.~sfs-note/x"), Status::NotFound);
}
