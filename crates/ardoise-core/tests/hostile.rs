//! Images falsifiées hors ligne (audit du 2026-12-24). Chaque essai écrit
//! un volume sain, le modifie comme le ferait quelqu'un qui tient le disque
//! éteint (sommes recalculées : aucune n'est liée à une clé), puis le
//! remonte : ce qui a été falsifié doit être refusé, jamais lu ni réécrit
//! en clair, et aucun parcours ne doit tourner sans fin.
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

use ardoise_core::{Error, Filesystem, FsWriter, MemDevice, Secret};
use ardoise_format::{DomainKind, FormatError, NodeContent, OBJ_ROOT, ObjectKind};
use common::chiffre::*;
use common::forge::{forge_entries, forge_node, forge_superblock};

const INJECTED: &[u8] = b"INJECTE-PAR-L-ATTAQUANT";
const REWRITTEN: &[u8] = b"PHRASE-WIFI-REECRITE-APRES-COUP";

fn cipher_mismatch<T: core::fmt::Debug>(r: Result<T, Error>) {
    assert!(
        matches!(
            r,
            Err(Error::Corrupted {
                reason: FormatError::CipherMismatch,
                ..
            })
        ),
        "attendu : refus pour chiffrement incohérent ; obtenu {r:?}"
    );
}

/// Remonte en écriture, avec de l'aléa, déverrouillé.
fn unlocked(dev: MemDevice) -> FsWriter<MemDevice> {
    let mut w = mount(dev, 9);
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    w
}

/// Le volume de l'audit : `prive/x` chiffré, validé. Rend l'image et les
/// identifiants de `prive` et de `x`.
fn private_file() -> (MemDevice, u64, u64) {
    let mut v = activated();
    let x = put(&mut v.w, v.prive, b"x", b"le vrai contenu, secret");
    v.w.sync().unwrap();
    (v.w.into_device(), v.prive, x)
}

/// A1 : le nœud d'un fichier chiffré est réécrit « en clair » (drapeau et
/// nonce retirés, contenu en ligne au choix de l'attaquant). Le fichier
/// reste dans son domaine chiffré : lecture et écriture le refusent, par
/// nom comme par identifiant, et rien de ce qu'on voulait y écrire ne
/// touche le disque en clair.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_file_made_clear_offline_is_refused_and_never_rewritten_in_clear() {
    let (mut dev, prive, x) = private_file();
    forge_node(&mut dev, x, |n| {
        n.object_nonce = None;
        n.size = INJECTED.len() as u64;
        n.blocks = 1;
        n.content = NodeContent::Inline(INJECTED.to_vec());
    });

    // L'écrivain, par l'identifiant : ce qu'on y écrit ne part pas en
    // clair (c'est d'abord cela que l'audit annonce), et rien n'en est lu.
    let mut w = unlocked(dev.clone());
    let written = w.write_at(x, 0, REWRITTEN, &mut budget());
    w.sync().unwrap();
    assert!(
        !contains(&image(w.committed().device()), REWRITTEN),
        "ce qu'on a voulu écrire dans le fichier falsifié est en clair sur le disque"
    );
    cipher_mismatch(written);
    cipher_mismatch(w.truncate(x, 4, &mut budget()));
    let mut buf = [0u8; 64];
    cipher_mismatch(w.read_at(x, 0, &mut buf, &mut budget()));
    assert_eq!(buf, [0u8; 64], "rien du contenu injecté n'est rendu");
    // Par le nom : la recherche et le listage le refusent déjà.
    cipher_mismatch(w.lookup(prive, b"x", &mut budget()));
    cipher_mismatch(w.list(prive, None, 8, &mut budget()));

    // Le lecteur seul, déverrouillé.
    let mut fs = Filesystem::mount(dev).unwrap();
    fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
    cipher_mismatch(fs.read_at(x, 0, &mut buf, &mut budget()));
    assert_eq!(buf, [0u8; 64]);
    cipher_mismatch(fs.lookup(prive, b"x", &mut budget()));
    cipher_mismatch(fs.list(prive, None, 8, &mut budget()));
}

/// A1, variante : le fichier est en plus rangé au domaine système (0), qui
/// ne chiffre jamais. Atteint par un dossier aux noms scellés, il doit être
/// de son domaine : refusé par nom, et le listage du dossier aussi.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_file_moved_offline_to_the_clear_system_domain_is_refused_by_name() {
    let (mut dev, prive, x) = private_file();
    forge_node(&mut dev, x, |n| {
        n.domain = 0;
        n.object_nonce = None;
        n.size = INJECTED.len() as u64;
        n.blocks = 1;
        n.content = NodeContent::Inline(INJECTED.to_vec());
    });
    let w = unlocked(dev);
    cipher_mismatch(w.lookup(prive, b"x", &mut budget()));
    cipher_mismatch(w.list(prive, None, 8, &mut budget()));
    cipher_mismatch(w.resolve(b"prive/x", &mut budget()));
    let fs = {
        let mut fs = Filesystem::mount(w.into_device()).unwrap();
        fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
        fs
    };
    cipher_mismatch(fs.lookup(prive, b"x", &mut budget()));
    cipher_mismatch(fs.resolve(b"prive/x", &mut budget()));
}

/// A1, variante : le nonce d'un sous-dossier est retiré, ses noms deviennent
/// « clairs » et l'attaquant y poserait les siens ; ce qu'on y créerait
/// ensuite aurait son nom en clair. Sous un dossier aux noms scellés, un
/// dossier a les siens scellés : refusé.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_subdirectory_whose_names_were_made_clear_offline_is_refused() {
    let mut v = activated();
    let b = &mut budget();
    let d = v.w.create(v.prive, b"d", ObjectKind::Directory, b).unwrap();
    v.w.sync().unwrap();
    let prive = v.prive;
    let mut dev = v.w.into_device();
    forge_node(&mut dev, d, |n| n.object_nonce = None);

    let w = unlocked(dev);
    cipher_mismatch(w.lookup(prive, b"d", &mut budget()));
    cipher_mismatch(w.list(prive, None, 8, &mut budget()));
    cipher_mismatch(w.resolve(b"prive/d", &mut budget()));
    // Par son identifiant seul, un dossier aux noms clairs d'un domaine
    // chiffré ne se distingue pas d'un dossier entré plein dans ce domaine
    // (permis) : c'est le chemin qui le refuse, et tout identifiant vient
    // d'un chemin.
}

/// Ce que la règle interdit ne se fabrique plus par l'interface : un objet
/// tenu par un dossier aux noms scellés ne quitte pas son domaine, et un
/// dossier aux noms clairs n'entre pas sous un dossier aux noms scellés.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn nothing_under_sealed_names_leaves_its_domain_or_enters_in_clear() {
    let mut v = activated();
    let b = &mut budget();
    let sub =
        v.w.create(v.prive, b"sub", ObjectKind::Directory, b)
            .unwrap();
    let other = v.w.create_domain(u64::MAX, 0, 0, DomainKind::User).unwrap();
    assert_eq!(v.w.set_domain(sub, other, b), Err(Error::CrossDomain));
    assert_eq!(v.w.move_to_domain(sub, other, b), Err(Error::CrossDomain));

    // Un dossier plein entré dans le domaine chiffré garde ses noms en
    // clair ; il ne passe pas sous `prive`, dont les noms sont scellés.
    let domain = v.w.stat(v.prive, b).unwrap().domain;
    let full =
        v.w.create(OBJ_ROOT, b"plein", ObjectKind::Directory, b)
            .unwrap();
    let inside =
        v.w.create(full, b"inside", ObjectKind::Directory, b)
            .unwrap();
    v.w.create(inside, b"deep", ObjectKind::Directory, b)
        .unwrap();
    v.w.move_to_domain(full, domain, b).unwrap();
    v.w.move_to_domain(inside, domain, b).unwrap();
    assert!(!v.w.sealed(full, b).unwrap());
    assert!(!v.w.sealed(inside, b).unwrap());
    let top =
        v.w.create(OBJ_ROOT, b"haut", ObjectKind::Directory, b)
            .unwrap();
    v.w.set_domain(top, domain, b).unwrap();
    assert!(v.w.sealed(top, b).unwrap());
    assert_eq!(
        v.w.rename((full, b"inside"), (top, b"inside"), false, b),
        Err(Error::CrossDomain)
    );
    v.w.sync().unwrap();
    let report = ardoise_core::check(
        &Filesystem::mount(v.w.into_device()).unwrap(),
        &ardoise_core::CheckLimits::default(),
    );
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// La vérification complète voit la même règle que l'exécution.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn check_reports_a_clear_child_under_sealed_names() {
    let (mut dev, _, x) = private_file();
    forge_node(&mut dev, x, |n| {
        n.domain = 0;
        n.object_nonce = None;
        n.size = 0;
        n.blocks = 1;
        n.content = NodeContent::Inline(Vec::new());
    });
    let report = ardoise_core::check(
        &Filesystem::mount(dev).unwrap(),
        &ardoise_core::CheckLimits::default(),
    );
    assert!(
        report.errors.iter().any(|&e| matches!(
            e,
            Error::Corrupted {
                object,
                reason: FormatError::CipherMismatch,
                ..
            } if object == x
        )),
        "{:?}",
        report.errors
    );
}

/// A3, au cœur : une entrée qui désigne un objet dont le parent n'est pas
/// ce dossier est refusée dès la recherche et le listage (un objet n'a
/// qu'un parent : ni cycle ni graphe ne se parcourt).
#[test]
fn an_entry_whose_object_has_another_parent_is_refused() {
    let mut dev = blank(512);
    let (a, inner) = {
        let mut w = mount(dev, 3);
        let b = &mut budget();
        let a = w.create(OBJ_ROOT, b"a", ObjectKind::Directory, b).unwrap();
        let inner = w.create(a, b"x", ObjectKind::Directory, b).unwrap();
        w.sync().unwrap();
        dev = w.into_device();
        (a, inner)
    };
    // `a/x` désigne maintenant `a` lui-même : un dossier qui se contient.
    forge_entries(&mut dev, a, |entries| entries[0].object = a);
    let _ = inner;
    let bad_parent = |r: Result<(), Error>| {
        assert!(
            matches!(
                r,
                Err(Error::Corrupted {
                    reason: FormatError::BadParent,
                    ..
                })
            ),
            "{r:?}"
        );
    };
    let fs = Filesystem::mount(dev.clone()).unwrap();
    bad_parent(fs.lookup(a, b"x", &mut budget()).map(|_| ()));
    bad_parent(fs.list(a, None, 8, &mut budget()).map(|_| ()));
    let w = mount(dev, 4);
    bad_parent(w.lookup(a, b"x", &mut budget()).map(|_| ()));
    bad_parent(w.list(a, None, 8, &mut budget()).map(|_| ()));
}

/// Relecture de la 0.21.7, M2 : un dossier aux noms scellés, non vide, ne
/// change pas de domaine — la clé de ses noms est celle de son domaine,
/// et ils devenaient tous illisibles. Refusé, et le dossier se liste
/// toujours.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_sealed_directory_with_names_never_changes_domain() {
    let mut v = activated();
    let b = &mut budget();
    let top =
        v.w.create(OBJ_ROOT, b"haut", ObjectKind::Directory, b)
            .unwrap();
    let from = v.w.stat(v.prive, b).unwrap().domain;
    v.w.set_domain(top, from, b).unwrap();
    assert!(v.w.sealed(top, b).unwrap());
    put(&mut v.w, top, b"dedans", b"contenu");
    v.w.sync().unwrap();
    let other =
        v.w.create_encrypted_domain(u64::MAX, 0, 0, DomainKind::Config)
            .unwrap();
    assert_eq!(v.w.move_to_domain(top, other, b), Err(Error::CrossDomain));
    assert_eq!(v.w.stat(top, b).unwrap().domain, from);
    let names: Vec<_> =
        v.w.list(top, None, 8, b)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
    assert_eq!(names, [b"dedans".to_vec()]);
}

/// Relecture de la 0.21.7, M3 : le drapeau « chiffré » du superbloc est
/// retiré hors ligne (une somme le garde, pas une clé). Les domaines
/// disent encore qu'ils chiffrent : l'écrivain, par lequel passe le
/// service, refuse le volume au lieu de le servir en clair.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_volume_whose_encryption_flag_was_removed_offline_is_not_served_in_clear() {
    let (mut dev, _, _) = private_file();
    forge_superblock(&mut dev, |sb| {
        sb.incompat &= !ardoise_format::INCOMPAT_ENCRYPTION;
    });
    let r = FsWriter::mount(dev, ardoise_core::WriteOptions::default());
    cipher_mismatch(r.map(|_| ()));
}

/// Relecture de la 0.21.7, m6 : l'écrivain **verrouillé** refuse lui aussi
/// d'écrire dans un fichier falsifié « en clair » d'un domaine chiffré, et
/// une rotation passe à côté sans le lire ni le resceller : il reste
/// refusé.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_forged_clear_file_is_refused_locked_and_survives_no_rotation() {
    let (mut dev, prive, x) = private_file();
    forge_node(&mut dev, x, |n| {
        n.object_nonce = None;
        n.size = INJECTED.len() as u64;
        n.content = NodeContent::Inline(INJECTED.to_vec());
    });
    let mut w = mount(dev.clone(), 9);
    cipher_mismatch(w.write_at(x, 0, REWRITTEN, &mut budget()));
    cipher_mismatch(w.truncate(x, 0, &mut budget()));
    assert!(!w.pending());
    let mut w = unlocked(dev);
    w.rotate(PHRASE, OTHER).unwrap();
    cipher_mismatch(w.lookup(prive, b"x", &mut budget()));
    let mut buf = [0u8; 64];
    cipher_mismatch(w.read_at(x, 0, &mut buf, &mut budget()));
}

/// A5 : deux dossiers dont chacun a l'autre pour parent (nœuds réécrits
/// hors ligne). Le format l'accepte. Une fois les deux modifiés (en
/// attente, donc lus sans rien débiter du budget), le renommage d'un
/// dossier vers l'un d'eux remontait de parent en parent sans fin.
#[test]
fn renaming_into_a_cycle_of_parents_ends() {
    let mut dev = blank(512);
    let (a, b) = {
        let mut w = mount(dev, 3);
        let bg = &mut budget();
        let a = w.create(OBJ_ROOT, b"a", ObjectKind::Directory, bg).unwrap();
        let b = w.create(OBJ_ROOT, b"b", ObjectKind::Directory, bg).unwrap();
        w.create(OBJ_ROOT, b"c", ObjectKind::Directory, bg).unwrap();
        w.sync().unwrap();
        dev = w.into_device();
        (a, b)
    };
    forge_node(&mut dev, a, |n| n.parent = b);
    forge_node(&mut dev, b, |n| n.parent = a);
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut w = mount(dev, 4);
        let bg = &mut budget();
        w.create(a, b"f", ObjectKind::File, bg).unwrap();
        w.create(b, b"g", ObjectKind::File, bg).unwrap();
        let r = w.rename((OBJ_ROOT, b"c"), (a, b"c"), false, bg);
        let _ = done.send(r);
    });
    let r = wait
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("le renommage ne finit pas : remontée des parents sans borne");
    assert!(
        matches!(
            r,
            Err(Error::Corrupted {
                reason: FormatError::BadParent,
                ..
            })
        ),
        "{r:?}"
    );
}

/// Relecture de la 0.22.0, m5 : la borne de A5 est le nombre d'objets que
/// le superbloc annonce, et un superbloc falsifié en annonce autant que le
/// volume a de blocs (seize millions de pas sur un grand volume, chacun
/// une lecture). Le cycle est reconnu dès qu'il est parcouru : en quelques
/// lectures, quelle que soit la borne.
#[test]
fn a_cycle_of_parents_is_found_in_a_few_steps() {
    let blocks = if cfg!(miri) { 256 } else { 4096 };
    let mut dev = blank(blocks);
    let mut w = mount(dev, 3);
    let bg = &mut budget();
    // Une chaîne de dossiers, dont les deux derniers se tiennent l'un
    // l'autre : la remontée entre dans le cycle après quelques pas.
    let mut chain = vec![OBJ_ROOT];
    for _ in 0..6 {
        let top = *chain.last().unwrap();
        chain.push(w.create(top, b"d", ObjectKind::Directory, bg).unwrap());
    }
    w.create(OBJ_ROOT, b"c", ObjectKind::Directory, bg).unwrap();
    w.sync().unwrap();
    dev = w.into_device();
    let (a, b) = (chain[1], chain[2]);
    forge_node(&mut dev, a, |n| n.parent = b);
    // Autant d'objets annoncés que la table en peut porter.
    forge_superblock(&mut dev, |sb| {
        sb.next_object = ardoise_format::radix_capacity(sb.object_table.level + 1).min(1 << 30);
    });
    let mut w = mount(dev, 4);
    let bound = w.objects_bound();
    assert!(bound >= 100, "{bound}");
    let bg = &mut budget();
    let r = w.rename((OBJ_ROOT, b"c"), (chain[6], b"c"), false, bg);
    assert!(
        matches!(
            r,
            Err(Error::Corrupted {
                reason: FormatError::BadParent,
                ..
            })
        ),
        "{r:?}"
    );
    assert!(
        bg.used() < bound / 2,
        "{} blocs lus, borne {bound}",
        bg.used()
    );
}
