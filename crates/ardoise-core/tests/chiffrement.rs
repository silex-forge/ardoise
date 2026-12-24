//! Chiffrement au repos (0.19.0) : les essais de la note de conception du
//! 2026-12-22 (§9) qui se jouent sur un volume en mémoire. Aléa des essais :
//! un générateur fixé (SplitMix64), jamais une vraie clé ni une vraie
//! phrase.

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

use std::collections::BTreeSet;

use ardoise_core::{
    BlockDevice, Budget, CheckLimits, Error, Filesystem, FsWriter, KeyState, Old, Secret,
    WriteOptions, check,
};
use ardoise_format::{BLOCK_SIZE, DomainKind, OBJ_ROOT, ObjectKind};
use common::chiffre::*;

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn confidentiality_the_witness_is_absent_from_the_image_and_present_in_clear() {
    let mut v = activated();
    let small = witness(11, 32);
    let big = witness(12, 20 * BLOCK_SIZE + 123);
    put(&mut v.w, v.prive, b"petit", &small);
    put(&mut v.w, v.prive, b"grand", &big);
    put(&mut v.w, v.home, b"clair", &small);
    v.w.sync().unwrap();
    let img = image(v.w.committed().device());
    // Le même témoin en clair, ailleurs : présent (l'essai voit ce qu'il
    // cherche).
    assert!(contains(&img, &small));
    let dev = v.w.into_device();
    let mut w = mount(dev, 2);
    let b = &mut budget();
    let (clair, _) = w.lookup(v.home, b"clair", b).unwrap();
    w.remove(v.home, b"clair", b).unwrap();
    w.sync().unwrap();
    let _ = clair;
    let img = image(w.committed().device());
    // Les blocs libérés gardent le clair (§6, rémanence) : le témoin court
    // est en ligne dans un nœud libéré ; on cherche donc le grand, qui
    // n'a jamais été écrit en clair, et la phrase, et la clé de secours.
    for at in (0..big.len() - 32).step_by(4093) {
        assert!(!contains(&img, &big[at..at + 32]), "témoin à {at}");
    }
    assert!(!contains(&img, &big[..16]));
    assert!(!contains(&img, PHRASE));
    assert!(!contains(&img, &v.recovery));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn locked_volume_serves_the_clear_part_and_refuses_encrypted_content() {
    let mut v = activated();
    let secret = witness(21, 5000);
    let id = put(&mut v.w, v.prive, b"secret", &secret);
    let clear = put(&mut v.w, v.home, b"clair", b"lisible");
    v.w.sync().unwrap();
    let mut fs = reopen(v.w);
    assert_eq!(fs.key_state().unwrap(), KeyState::Locked);
    // Domaine en clair servi, forme du chiffré visible, contenu refusé ;
    // aucun nom ne sort d'un dossier aux noms chiffrés (0.21.0).
    assert_eq!(read(&fs, clear).unwrap(), b"lisible");
    assert_eq!(fs.stat(id, &mut budget()).unwrap().size, 5000);
    assert_eq!(fs.list(v.prive, None, 8, &mut budget()), Err(Error::Locked));
    assert_eq!(
        fs.lookup(v.prive, b"secret", &mut budget()),
        Err(Error::Locked)
    );
    assert_eq!(read(&fs, id), Err(Error::Locked));
    // `check` vérifie tout sans clé.
    let report = check(&fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // Mauvaise phrase, puis la bonne, puis la clé de secours.
    assert_eq!(fs.unlock(Secret::Passphrase(OTHER)), Err(Error::BadSecret));
    assert_eq!(fs.unlock(Secret::Passphrase(b"")), Err(Error::BadSecret));
    fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
    assert_eq!(fs.key_state().unwrap(), KeyState::Unlocked);
    assert_eq!(read(&fs, id).unwrap(), secret);
    assert_eq!(
        fs.lookup(v.prive, b"secret", &mut budget()),
        Ok((id, ObjectKind::File))
    );
    fs.lock();
    assert_eq!(read(&fs, id), Err(Error::Locked));
    fs.unlock(Secret::Recovery(&v.recovery)).unwrap();
    assert_eq!(read(&fs, id).unwrap(), secret);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn locked_reading_stops_before_the_extent_tree() {
    let mut v = activated();
    // Plus d'étendues de 16 blocs qu'un nœud scellé n'en tient (42) : un
    // arbre d'étendues.
    let big = witness(23, 43 * 16 * BLOCK_SIZE);
    let id = put(&mut v.w, v.prive, b"arbre", &big);
    v.w.sync().unwrap();
    let mut fs = reopen(v.w);
    // Verrouillé : refusé sans rien lire de l'arbre, quel qu'en soit
    // l'état (le lecteur indépendant fait de même).
    let mut node_only = Budget::new(64);
    fs.stat(id, &mut node_only).unwrap();
    let mut b = Budget::new(64);
    assert_eq!(fs.read_at(id, 0, &mut [0; 8], &mut b), Err(Error::Locked));
    assert_eq!(b.used(), node_only.used(), "seul le nœud est lu");
    fs.unlock(Secret::Recovery(&v.recovery)).unwrap();
    assert_eq!(read(&fs, id).unwrap(), big);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn locked_writer_refuses_everything_by_name_then_removes_once_unlocked() {
    let mut v = activated();
    let id = put(&mut v.w, v.prive, b"secret", &witness(31, 3 * BLOCK_SIZE));
    let inline = put(&mut v.w, v.prive, b"court", b"en ligne");
    v.w.sync().unwrap();
    let domain = v.w.stat(id, &mut budget()).unwrap().domain;
    let mut w = mount(v.w.into_device(), 3);
    let b = &mut budget();
    assert_eq!(w.write_at(id, 0, b"x", b), Err(Error::Locked));
    assert_eq!(w.truncate(id, 1, b), Err(Error::Locked));
    assert_eq!(
        w.create(v.prive, b"neuf", ObjectKind::File, b),
        Err(Error::Locked)
    );
    assert_eq!(w.read_at(id, 0, &mut [0; 4], b), Err(Error::Locked));
    // Noms chiffrés (0.21.0) : verrouillé, rien ne se crée, ne se retire
    // ni ne se renomme, faute de pouvoir nommer.
    assert_eq!(
        w.create(v.prive, b"sous", ObjectKind::Directory, b),
        Err(Error::Locked)
    );
    assert_eq!(w.remove(v.prive, b"secret", b), Err(Error::Locked));
    assert_eq!(
        w.rename((v.prive, b"secret"), (v.prive, b"autre"), false, b),
        Err(Error::Locked)
    );
    assert!(!w.pending(), "aucun refus ne laisse de trace");
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    let before = w.domains()[domain as usize].usage;
    w.remove(v.prive, b"secret", b).unwrap();
    w.remove(v.prive, b"court", b).unwrap();
    w.sync().unwrap();
    let after = w.domains()[domain as usize].usage;
    // Les deux fichiers (4 + 1 blocs) et la feuille du dossier, vidé.
    assert_eq!(before - after, 4 + 1 + 1, "quota rendu");
    let _ = inline;
    let fs = reopen(w);
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn every_rewrite_draws_a_fresh_nonce() {
    let mut v = activated();
    let id = put(&mut v.w, v.prive, b"f", &[1u8; 2 * BLOCK_SIZE]);
    v.w.sync().unwrap();
    let mut seen = BTreeSet::new();
    let mut old = None;
    for i in 0..300u32 {
        v.w.write_at(id, 7, &i.to_le_bytes(), &mut budget())
            .unwrap();
        v.w.sync().unwrap();
        let exts = v.w.committed().extents(id, &mut budget()).unwrap();
        for e in exts {
            assert!(seen.insert(e.seal.unwrap().nonce), "nonce réemployé");
        }
        // Une image d'une génération ancienne, gardée (0.21.1 : avant, la
        // copie était celle de la dernière génération).
        if i == 100 {
            old = Some(v.w.committed().device().clone());
        }
    }
    // Revenir à cette génération ancienne et réécrire : les nonces des
    // 199 générations suivantes, perdues pour le volume, ne reviennent pas.
    let old = old.unwrap();
    let mut w = mount(old, 99);
    let generation = w.committed().superblock().generation;
    assert!(generation < v.w.committed().superblock().generation - 150);
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    w.write_at(id, 0, b"rejoue", &mut budget()).unwrap();
    w.sync().unwrap();
    for e in w.committed().extents(id, &mut budget()).unwrap() {
        assert!(seen.insert(e.seal.unwrap().nonce), "nonce réemployé");
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn without_entropy_nothing_encrypted_is_written() {
    let mut v = activated();
    let id = put(&mut v.w, v.prive, b"f", b"avant");
    v.w.sync().unwrap();
    let dev = v.w.into_device();
    let before = image(&dev);
    // Sans source : refus à l'opération.
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    assert_eq!(
        w.write_at(id, 0, b"apres", &mut budget()),
        Err(Error::NoEntropy)
    );
    // Une source qui tombe en route : refus à la validation, rien
    // d'écrit, et la validation suivante repart avec une source vivante.
    let (s, alive) = source(5);
    w.set_entropy(s).unwrap();
    w.write_at(id, 0, b"apres", &mut budget()).unwrap();
    alive.set(false);
    assert_eq!(w.sync().map(drop), Err(Error::NoEntropy));
    assert_eq!(image(w.committed().device()), before);
    alive.set(true);
    w.sync().unwrap();
    assert_eq!(read(w.committed(), id).unwrap(), b"apres");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn change_of_passphrase_keeps_the_recovery_key() {
    let mut v = activated();
    let id = put(&mut v.w, v.prive, b"f", b"contenu");
    v.w.sync().unwrap();
    assert_eq!(v.w.change_passphrase(OTHER, PHRASE), Err(Error::BadSecret));
    assert_eq!(v.w.change_passphrase(PHRASE, OTHER), Ok(Old::Erased));
    let mut fs = reopen(v.w);
    assert_eq!(fs.unlock(Secret::Passphrase(PHRASE)), Err(Error::BadSecret));
    fs.unlock(Secret::Passphrase(OTHER)).unwrap();
    assert_eq!(read(&fs, id).unwrap(), b"contenu");
    fs.lock();
    fs.unlock(Secret::Recovery(&v.recovery)).unwrap();
    assert_eq!(read(&fs, id).unwrap(), b"contenu");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn rotation_reseals_everything_in_one_generation() {
    let mut v = activated();
    let small = put(&mut v.w, v.prive, b"petit", b"en ligne");
    let big_data = witness(41, 40 * BLOCK_SIZE + 9);
    let big = put(&mut v.w, v.prive, b"grand", &big_data);
    let clear = put(&mut v.w, v.home, b"clair", b"en clair");
    v.w.sync().unwrap();
    let generation = v.w.committed().superblock().generation;
    let old_nonces: Vec<_> =
        v.w.committed()
            .extents(big, &mut budget())
            .unwrap()
            .iter()
            .map(|e| e.seal.unwrap().nonce)
            .collect();
    let (fresh, left) = v.w.rotate(PHRASE, OTHER).unwrap();
    assert_eq!(left, Old::Erased);
    assert_ne!(fresh, v.recovery);
    // Une génération rescelle tout ; la suivante remplace le superbloc
    // d'avant, que l'ancienne phrase ouvrait encore (0.22.0, constat A6).
    assert_eq!(v.w.committed().superblock().generation, generation + 2);
    for e in v.w.committed().extents(big, &mut budget()).unwrap() {
        assert!(!old_nonces.contains(&e.seal.unwrap().nonce));
    }
    assert!(
        v.w.domains()
            .iter()
            .filter(|d| d.encrypted())
            .all(|d| d.key_version == (ardoise_core::BOUND_KEY_VERSION | 2))
    );
    let mut fs = reopen(v.w);
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
    assert_eq!(fs.unlock(Secret::Passphrase(PHRASE)), Err(Error::BadSecret));
    assert_eq!(
        fs.unlock(Secret::Recovery(&v.recovery)),
        Err(Error::BadSecret)
    );
    fs.unlock(Secret::Recovery(&fresh)).unwrap();
    assert_eq!(read(&fs, small).unwrap(), b"en ligne");
    assert_eq!(read(&fs, big).unwrap(), big_data);
    assert_eq!(read(&fs, clear).unwrap(), b"en clair");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_that_does_not_fit_changes_nothing() {
    let mut v = activated();
    let big = put(&mut v.w, v.prive, b"grand", &witness(51, 64 * BLOCK_SIZE));
    v.w.sync().unwrap();
    let dev = v.w.into_device();
    let before = image(&dev);
    let small = WriteOptions {
        max_pending: 16 * BLOCK_SIZE as u64,
        ..WriteOptions::default()
    };
    let mut w = mount_with(dev, 6, small);
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    assert_eq!(w.rotate(PHRASE, OTHER).map(drop), Err(Error::PendingLimit));
    assert_eq!(image(w.committed().device()), before);
    // Les anciennes clés servent toujours.
    assert_eq!(read(w.committed(), big).unwrap().len(), 64 * BLOCK_SIZE);
    assert!(!w.pending());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn quotas_count_the_whole_rewritten_extent_and_sealed_inline_data() {
    let mut v = activated();
    let b = &mut budget();
    // Données en ligne : 3 032 octets au plus, scellées.
    let a = put(&mut v.w, v.prive, b"a", &[3u8; 3032]);
    let c = put(&mut v.w, v.prive, b"c", &[3u8; 3033]);
    v.w.sync().unwrap();
    assert_eq!(v.w.stat(a, b).unwrap().blocks, 1);
    assert_eq!(v.w.stat(c, b).unwrap().blocks, 2);
    // Un octet dans une étendue de 16 blocs : les 16 sont relus et
    // réécrits, et la mémoire en attente les compte avant la validation.
    let f = put(&mut v.w, v.prive, b"f", &[5u8; 16 * BLOCK_SIZE]);
    v.w.sync().unwrap();
    v.w.write_at(f, 5 * BLOCK_SIZE as u64, b"!", b).unwrap();
    assert!(v.w.pending_memory() >= 16 * BLOCK_SIZE as u64);
    v.w.sync().unwrap();
    // Au ras du quota : réécrire dans l'étendue passe, grandir est
    // refusé avant toute écriture.
    let d = v.w.stat(f, b).unwrap().domain;
    let usage = v.w.domains()[d as usize].usage;
    v.w.set_limit(d, usage).unwrap();
    v.w.sync().unwrap();
    let before = image(v.w.committed().device());
    assert_eq!(
        v.w.write_at(f, 16 * BLOCK_SIZE as u64, b"+", b),
        Err(Error::QuotaExceeded)
    );
    assert!(!v.w.pending());
    v.w.write_at(f, 0, b"?", b).unwrap();
    v.w.sync().unwrap();
    assert_ne!(image(v.w.committed().device()), before);
    let fs = reopen(v.w);
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_encrypted_file_does_not_change_domain() {
    let mut v = activated();
    let b = &mut budget();
    put(&mut v.w, v.prive, b"f", b"x");
    put(&mut v.w, v.home, b"g", b"y");
    assert_eq!(
        v.w.rename((v.prive, b"f"), (v.home, b"f"), false, b),
        Err(Error::CrossDomain)
    );
    assert_eq!(
        v.w.rename((v.home, b"g"), (v.prive, b"g"), false, b),
        Err(Error::CrossDomain)
    );
    // Dans son domaine, il se renomme.
    let sub =
        v.w.create(v.prive, b"sous", ObjectKind::Directory, b)
            .unwrap();
    v.w.rename((v.prive, b"f"), (sub, b"f"), false, b).unwrap();
    v.w.sync().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn activation_marks_the_volume_and_refuses_a_second_time() {
    let mut w = mount(blank(1024), 8);
    assert_eq!(w.key_state().unwrap(), KeyState::Clear);
    assert_eq!(w.activate(b"").map(drop), Err(Error::BadSecret));
    let gen0 = w.committed().superblock().generation;
    w.activate(PHRASE).unwrap();
    assert_eq!(w.committed().superblock().generation, gen0 + 1);
    // Chiffrement (bit 0) et dates (bit 1, 0.20.0).
    assert_eq!(w.committed().superblock().incompat, 1 | 2);
    assert_eq!(w.key_state().unwrap(), KeyState::Unlocked);
    assert_eq!(w.activate(PHRASE).map(drop), Err(Error::Exists));
    // Un volume en clair qu'on écrit reste en clair : seules les dates
    // (0.20.0) le marquent.
    let mut clear = mount(blank(1024), 9);
    put(&mut clear, OBJ_ROOT, b"f", b"x");
    clear.sync().unwrap();
    assert_eq!(clear.committed().superblock().incompat, 2);
    assert_eq!(
        clear
            .create_encrypted_domain(1, 0, 0, DomainKind::Config)
            .map(drop),
        Err(Error::NotEncrypted)
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn reformat_gives_a_new_encrypted_volume() {
    let mut w = mount(blank(1024), 10);
    // Ce que l'ancien volume tenait en clair, dans la version en cours
    // comme dans une version remplacée (bloc libéré, pas effacé).
    let old = witness(31, 3 * BLOCK_SIZE);
    let replaced = witness(32, 2 * BLOCK_SIZE);
    put(&mut w, OBJ_ROOT, b"remplace", &replaced);
    w.sync().unwrap();
    let id = w.lookup(OBJ_ROOT, b"remplace", &mut budget()).unwrap().0;
    w.write_at(id, 0, &witness(33, 2 * BLOCK_SIZE), &mut budget())
        .unwrap();
    put(&mut w, OBJ_ROOT, b"ancien", &old);
    w.sync().unwrap();
    assert!(contains(&image(w.committed().device()), &old[..64]));
    assert!(contains(&image(w.committed().device()), &replaced[..64]));
    let uuid = w.committed().superblock().uuid;
    let recovery = w.reformat_encrypted(PHRASE, 5_000).unwrap();
    assert_ne!(w.committed().superblock().uuid, uuid);
    // Rien de l'ancien volume ne survit sur la partition.
    let after = image(w.committed().device());
    assert!(!contains(&after, &old[..64]));
    assert!(!contains(&after, &replaced[..64]));
    assert_eq!(
        w.lookup(OBJ_ROOT, b"ancien", &mut budget()),
        Err(Error::NotFound)
    );
    let mut fs = reopen(w);
    fs.unlock(Secret::Recovery(&recovery)).unwrap();
    assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
}

/// L'aléa qui tombe en panne à n'importe quel tirage d'un reformatage
/// chiffré (0.21.1, relecture A2) : refusé `NoEntropy`, image identique à
/// l'octet, volume toujours inscriptible. Tout l'aléa se tire avant la
/// première écriture destructive.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_reformat_whose_randomness_fails_at_any_draw_changes_nothing() {
    let mut refused = 0;
    for n in 0.. {
        let mut w = FsWriter::mount(blank(256), WriteOptions::default()).unwrap();
        let (src, left) = countdown(40 + n);
        w.set_entropy(src).unwrap();
        put(&mut w, OBJ_ROOT, b"clair", b"lisible");
        w.sync().unwrap();
        let before = image(w.committed().device());
        left.set(n);
        match w.reformat_encrypted(PHRASE, 5_000) {
            Err(e) => {
                assert_eq!(e, Error::NoEntropy, "panne au tirage {n}");
                assert!(
                    image(w.committed().device()) == before,
                    "image changée, tirage {n}"
                );
                assert!(!w.read_only(), "tirage {n}");
                left.set(u64::MAX);
                put(&mut w, OBJ_ROOT, b"encore", b"inscriptible");
                w.sync().unwrap();
                refused += 1;
            }
            Ok(_) => break,
        }
    }
    assert!(refused >= 3, "{refused} tirages essayés");
}

/// Les étapes du reformatage chiffré (0.21.2, pour le journal du service
/// et le point d'arrêt des scénarios de coupure) : appelées une fois
/// chacune, dans l'ordre, et chacune laisse sur le périphérique, déjà
/// vidé, l'état que sa documentation annonce.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn each_reformat_step_leaves_the_state_it_announces() {
    use ardoise_core::Activation;
    let mut w = mount(blank(256), 41);
    put(&mut w, OBJ_ROOT, b"clair", b"lisible");
    w.sync().unwrap();
    let before = image(w.committed().device());
    let mut seen = Vec::new();
    let recovery = w
        .reformat_encrypted_watched(PHRASE, 5_000, &mut |step, dev| {
            seen.push((step, dev.clone()));
        })
        .unwrap();
    let steps: Vec<Activation> = seen.iter().map(|(s, _)| *s).collect();
    assert_eq!(steps, Activation::ALL);
    let names: Vec<&str> = steps.iter().map(|s| s.name()).collect();
    assert_eq!(
        names,
        ["alea", "superblocs", "blocs", "construit", "active"]
    );
    for (step, dev) in seen {
        let bytes = image(&dev);
        match step {
            // Rien d'écrit : l'ancien volume, à l'octet.
            Activation::Drawn => assert!(bytes == before),
            // La marque d'effacement au bloc 0 (0.22.0) et plus aucun
            // superbloc : à reformater pour `claim`.
            Activation::SuperblocksWiped => {
                assert!(bytes[..BLOCK_SIZE] == ardoise_format::erasing_block());
                assert!(Filesystem::mount(dev).is_err());
                assert!(
                    contains(&bytes, b"lisible"),
                    "le reste n'est pas encore effacé"
                );
            }
            // Tout à zéro, la marque exceptée.
            Activation::BlocksWiped => {
                assert!(bytes[..BLOCK_SIZE] == ardoise_format::erasing_block());
                assert!(bytes[BLOCK_SIZE..].iter().all(|&b| b == 0));
            }
            // Neuf, en clair, vide ; la marque est ôtée.
            Activation::Built => {
                assert!(bytes[..BLOCK_SIZE].iter().all(|&b| b == 0));
                let fs = Filesystem::mount(dev).unwrap();
                assert_eq!(fs.key_state().unwrap(), KeyState::Clear);
                assert!(
                    fs.list(OBJ_ROOT, None, 8, &mut budget())
                        .unwrap()
                        .is_empty()
                );
            }
            // Neuf, chiffré : la phrase et la clé de secours l'ouvrent.
            Activation::Activated => {
                let mut fs = Filesystem::mount(dev.clone()).unwrap();
                assert_eq!(fs.key_state().unwrap(), KeyState::Locked);
                fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
                let mut fs = Filesystem::mount(dev).unwrap();
                fs.unlock(Secret::Recovery(&recovery)).unwrap();
            }
        }
    }
}

/// La limite de §4.3, écrite et non cachée : une image ancienne remise
/// en place, avec ses anciens pointeurs d'étendue, se lit sans erreur.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn rollback_to_an_old_image_is_accepted() {
    let mut v = activated();
    let id = put(&mut v.w, v.prive, b"f", b"ancienne version");
    v.w.sync().unwrap();
    let old = v.w.committed().device().clone();
    v.w.write_at(id, 0, b"nouvelle version", &mut budget())
        .unwrap();
    v.w.sync().unwrap();
    let mut fs = Filesystem::mount(old).unwrap();
    fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
    assert_eq!(read(&fs, id).unwrap(), b"ancienne version");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_flipped_data_block_is_refused_without_panic() {
    let mut v = activated();
    let data = witness(61, 3 * BLOCK_SIZE);
    let id = put(&mut v.w, v.prive, b"f", &data);
    v.w.sync().unwrap();
    let e = v.w.committed().extents(id, &mut budget()).unwrap()[0];
    let mut dev = v.w.into_device();
    for bit in [0usize, 77, 4095 * 8, 2 * BLOCK_SIZE * 8 + 5] {
        let block = e.physical + (bit / 8 / BLOCK_SIZE) as u64;
        dev.block_mut(block).unwrap()[bit / 8 % BLOCK_SIZE] ^= 1 << (bit % 8);
        let mut fs = Filesystem::mount(dev.clone()).unwrap();
        fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
        assert!(matches!(read(&fs, id), Err(Error::Corrupted { .. })));
        dev.block_mut(block).unwrap()[bit / 8 % BLOCK_SIZE] ^= 1 << (bit % 8);
    }
    let _ = dev.block_count();
}
