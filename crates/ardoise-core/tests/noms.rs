//! Noms chiffrés (0.21.0, étape 2 de la note du 2026-12-22) : un essai par
//! propriété, sur un volume en mémoire. Aléa fixé, phrases publiques.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use std::collections::BTreeSet;

use ardoise_core::{CheckLimits, Error, Filesystem, FsWriter, MemDevice, Secret, check};
use ardoise_format::{BLOCK_SIZE, ObjectKind};
use common::chiffre::*;

/// Un nom « aléatoire » public de 40 caractères, propre à un essai.
fn name(seed: u64) -> Vec<u8> {
    witness(seed, 20)
        .iter()
        .flat_map(|b| format!("{b:02x}").into_bytes())
        .collect()
}

/// Toutes les entrées de `dir`, par pages de `page`, noms triés.
fn all(w: &FsWriter<MemDevice>, dir: u64, page: usize) -> Vec<(Vec<u8>, u64)> {
    let mut out = Vec::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let list = w.list(dir, after.as_deref(), page, &mut budget()).unwrap();
        let Some(last) = list.last() else { break };
        after = Some(last.name.clone());
        out.extend(list.into_iter().map(|e| (e.name, e.object)));
    }
    let n = out.len();
    out.sort();
    out.dedup();
    assert_eq!(out.len(), n, "aucune entrée rendue deux fois");
    out
}

fn all_fs(fs: &Filesystem<MemDevice>, dir: u64) -> Vec<(Vec<u8>, u64)> {
    let mut out: Vec<_> = fs
        .list(dir, None, usize::MAX, &mut budget())
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.object))
        .collect();
    out.sort();
    out
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn confidentiality_no_name_of_a_sealed_dir_reaches_the_image() {
    let mut v = activated();
    let b = &mut budget();
    let sous =
        v.w.create(v.prive, b"sous", ObjectKind::Directory, b)
            .unwrap();
    let (n1, n2, n3) = (name(1), name(2), name(3));
    put(&mut v.w, v.prive, &n1, b"x");
    v.w.create(v.prive, &n2, ObjectKind::Directory, b).unwrap();
    put(&mut v.w, sous, &n3, b"y");
    v.w.rename((v.prive, &n1), (sous, &name(4)), false, b)
        .unwrap();
    v.w.sync().unwrap();
    let img = image(v.w.committed().device());
    for (i, n) in [n1, n2, n3, name(4)].iter().enumerate() {
        assert!(!contains(&img, n), "nom {i}");
        assert!(!contains(&img, &n[..12]), "début du nom {i}");
    }
    // Le témoin : le même nom dans un dossier en clair est dans l'image.
    let clair = name(5);
    put(&mut v.w, v.home, &clair, b"z");
    v.w.sync().unwrap();
    assert!(contains(&image(v.w.committed().device()), &clair));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn unlocked_a_sealed_dir_behaves_like_a_clear_one() {
    let mut v = activated();
    let b = &mut budget();
    // Les mêmes opérations dans un dossier aux noms chiffrés et dans un
    // dossier en clair ; assez d'entrées pour plusieurs feuilles.
    let sealed = v.w.create(v.prive, b"d", ObjectKind::Directory, b).unwrap();
    let clear = v.w.create(v.home, b"d", ObjectKind::Directory, b).unwrap();
    for dir in [sealed, clear] {
        for i in 0..150 {
            let n = format!("fichier-{i:03}");
            put(&mut v.w, dir, n.as_bytes(), &[i as u8; 3]);
        }
        v.w.create(dir, b"sous", ObjectKind::Directory, b).unwrap();
        v.w.rename((dir, b"fichier-000"), (dir, b"renomme"), false, b)
            .unwrap();
        v.w.rename((dir, b"fichier-001"), (dir, b"fichier-002"), true, b)
            .unwrap();
        let sous = v.w.lookup(dir, b"sous", b).unwrap().0;
        v.w.rename((dir, b"fichier-003"), (sous, b"deplace"), false, b)
            .unwrap();
        v.w.remove(dir, b"fichier-004", b).unwrap();
        assert_eq!(
            v.w.create(dir, b"fichier-005", ObjectKind::File, b),
            Err(Error::Exists)
        );
        assert_eq!(
            v.w.rename((dir, b"fichier-006"), (dir, b"fichier-007"), false, b),
            Err(Error::Exists)
        );
        assert_eq!(v.w.lookup(dir, b"fichier-004", b), Err(Error::NotFound));
        assert_eq!(v.w.lookup(dir, b"fichier-001", b), Err(Error::NotFound));
    }
    let names = |w: &FsWriter<MemDevice>, dir| -> Vec<Vec<u8>> {
        all(w, dir, 7).into_iter().map(|(n, _)| n).collect()
    };
    // En attente, puis validé, puis relu par un lecteur déverrouillé.
    assert_eq!(names(&v.w, sealed), names(&v.w, clear));
    assert_eq!(names(&v.w, sealed).len(), 148);
    v.w.sync().unwrap();
    assert_eq!(names(&v.w, sealed), names(&v.w, clear));
    for (n, id) in all(&v.w, sealed, 64) {
        assert_eq!(v.w.lookup(sealed, &n, b).unwrap().0, id);
    }
    assert_eq!(v.w.stat(sealed, b).unwrap().size, 148);
    let mut fs = reopen(v.w);
    fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
    let left: Vec<_> = all_fs(&fs, sealed).into_iter().map(|(n, _)| n).collect();
    let right: Vec<_> = all_fs(&fs, clear).into_iter().map(|(n, _)| n).collect();
    assert_eq!(left, right);
    let report = check(&fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn locked_a_sealed_dir_reveals_no_name_and_still_checks() {
    let mut v = activated();
    let b = &mut budget();
    let sous =
        v.w.create(v.prive, b"sous", ObjectKind::Directory, b)
            .unwrap();
    let id = put(&mut v.w, sous, b"secret", b"x");
    v.w.sync().unwrap();
    let fs = reopen(v.w);
    for dir in [v.prive, sous] {
        assert_eq!(fs.list(dir, None, 8, b), Err(Error::Locked));
        assert_eq!(fs.list(dir, Some(b"a"), 8, b), Err(Error::Locked));
    }
    assert_eq!(fs.lookup(sous, b"secret", b), Err(Error::Locked));
    assert_eq!(fs.resolve(b"prive/sous/secret", b), Err(Error::Locked));
    // `check` vérifie la forme des noms, leur ordre et leur compte, sans
    // clé.
    let report = check(&fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let _ = id;
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn without_entropy_no_name_is_sealed_and_nothing_changes() {
    let mut v = activated();
    v.w.sync().unwrap();
    let dev = v.w.committed().device().clone();
    let (src, alive) = source(9);
    let mut w = FsWriter::mount(v.w.into_device(), ardoise_core::WriteOptions::default()).unwrap();
    w.set_entropy(src).unwrap();
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    alive.set(false);
    let b = &mut budget();
    // Fichier (nonce d'objet) ou dossier, le nom ne se scelle pas.
    for kind in [ObjectKind::File, ObjectKind::Directory] {
        assert_eq!(w.create(v.prive, b"n", kind, b), Err(Error::NoEntropy));
    }
    assert!(!w.pending());
    w.sync().unwrap();
    assert_eq!(image(w.committed().device()), image(&dev));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn rotation_reseals_every_name_under_the_new_key() {
    let mut v = activated();
    let b = &mut budget();
    let sous =
        v.w.create(v.prive, b"sous", ObjectKind::Directory, b)
            .unwrap();
    for i in 0..40 {
        put(&mut v.w, sous, format!("n{i}").as_bytes(), b"v");
    }
    v.w.sync().unwrap();
    let before = all(&v.w, sous, 16);
    let old = v.w.committed().device().clone();
    let (recovery, _) = v.w.rotate(PHRASE, OTHER).unwrap();
    assert_eq!(all(&v.w, sous, 16), before);
    let mut fs = reopen(v.w);
    // L'ancienne phrase n'ouvre plus rien ; la nouvelle et la clé de
    // secours neuve ouvrent les noms.
    assert_eq!(fs.unlock(Secret::Passphrase(PHRASE)), Err(Error::BadSecret));
    fs.unlock(Secret::Recovery(&recovery)).unwrap();
    assert_eq!(all_fs(&fs, sous), before);
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
    // L'ancien volume garde ses anciens noms, sous l'ancienne clé.
    let mut was = Filesystem::mount(old).unwrap();
    was.unlock(Secret::Recovery(&v.recovery)).unwrap();
    assert_eq!(all_fs(&was, sous), before);
}

/// La limite, écrite : sans clé, un disque volé montre la forme
/// (arborescence, nombre d'entrées de chaque dossier), la taille exacte et
/// les dates de chaque fichier ; et une image ancienne remise en place
/// rend ses anciens noms, acceptés.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn limits_shape_sizes_and_dates_stay_visible_and_rollback_is_accepted() {
    let mut v = activated();
    v.w.set_clock(1_700_000_000_000_000_000);
    let b = &mut budget();
    let sous =
        v.w.create(v.prive, b"sous", ObjectKind::Directory, b)
            .unwrap();
    let id = put(&mut v.w, sous, b"ancien", &[7; 5 * BLOCK_SIZE + 3]);
    v.w.sync().unwrap();
    let old = v.w.committed().device().clone();
    v.w.rename((sous, b"ancien"), (sous, b"nouveau"), false, b)
        .unwrap();
    v.w.sync().unwrap();
    let fs = reopen(v.w);
    let st = fs.stat(id, b).unwrap();
    assert_eq!(st.size, (5 * BLOCK_SIZE + 3) as u64, "taille visible");
    assert_eq!(st.modified, Some(1_700_000_000_000_000_000), "date visible");
    assert_eq!(st.parent, sous, "forme visible");
    assert_eq!(
        fs.stat(sous, b).unwrap().size,
        1,
        "nombre d'entrées visible"
    );
    // Retour arrière : l'image d'avant, déverrouillée, rend l'ancien nom.
    let mut was = Filesystem::mount(old).unwrap();
    was.unlock(Secret::Passphrase(PHRASE)).unwrap();
    assert_eq!(was.lookup(sous, b"ancien", b).unwrap().0, id);
    let names: BTreeSet<_> = all_fs(&was, sous).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, BTreeSet::from([b"ancien".to_vec()]));
}
