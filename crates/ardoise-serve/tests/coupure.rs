//! Une activation coupée à chacune de ses cinq étapes, puis le démarrage
//! suivant d'`ardoised` refait par ses vraies pièces (0.21.3) : la
//! partition prise par `claim` d'`ardoise-disk`, le volume servi par
//! `Server`, la table des clients admise comme le fait le service. Après
//! chaque coupure, le démarrage sert la partition ; verrouillée, elle
//! admet le client des clés, qui déverrouille, et la réadmission pose ce
//! qui manquait (`home`, comptes et quotas). Phrases d'essai publiques,
//! aléa fixé.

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

use std::cell::RefCell;
use std::rc::Rc;

use ardoise_core::{
    Activation, BuildOptions, Dir, EntropySource, Entry, FsWriter, MemDevice, RandomError,
    WriteOptions, build,
};
use ardoise_disk::{Fresh, Origin, claim};
use ardoise_proto::KeyState;
use ardoise_serve::{ArdoiseVolume, Readmission, Server, parse_table};
use common::*;

const TABLE: &[u8] = b"17:bureau:partage+cles:1M/64;14:reseau:prive:64K/16";
const BUREAU: u64 = 17;
const RESEAU: u64 = 14;
const PHRASE: &[u8] = b"phrase d'essai des coupures";
const BLOCKS: u64 = 2048;

struct Fixed(u64);

impl EntropySource for Fixed {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        for chunk in out.chunks_mut(8) {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
        Ok(())
    }
}

/// `system/version`, comme `partition::system` d'`ardoised`.
fn system() -> Dir {
    tree(&[("system/version", b"0.21.3")])
}

/// L'arbre d'une partition vierge, comme `partition::welcome`.
fn welcome() -> Dir {
    let mut root = system();
    let Entry::Dir(home) = tree(&[("home/Bienvenue.txt", b"bonjour")])
        .entries
        .remove(b"home".as_slice())
        .unwrap()
    else {
        panic!()
    };
    root.entries.insert(b"home".to_vec(), Entry::Dir(home));
    root
}

/// Le démarrage d'`ardoised` sur la partition : prise, puis admission de
/// la table ; rend le serveur et l'origine du volume.
fn boot(dev: MemDevice) -> (Shared, Origin) {
    let root = welcome();
    let fresh = Fresh {
        root: &root,
        uuid: [4; 16],
        time: 1_000,
    };
    let options = WriteOptions {
        allow_volatile: true,
        ..WriteOptions::default()
    };
    let (mut w, origin) = claim(dev, &fresh, options).expect("partition prise");
    w.set_entropy(Box::new(Fixed(77))).unwrap();
    let server = Server::new(ArdoiseVolume::new(w).formatting_onto(system));
    let server = Rc::new(RefCell::new(server));
    admit(&server);
    (server, origin)
}

/// L'admission d'`ardoised` (`admit` de `main.rs`) : chaque client admis
/// (un refus arrête le service pour de bon), comptes, validation. Rend
/// les comptes appliqués.
fn admit(server: &Shared) -> usize {
    let table = parse_table(TABLE).unwrap();
    let mut s = server.borrow_mut();
    s.allow_derive();
    for admission in &table {
        s.admit(admission, 1_000)
            .unwrap_or_else(|e| panic!("{e:?} : ardoised s'arrêterait (private folder refused)"));
    }
    let applied = s
        .account(&table, 1_000)
        .iter()
        .filter(|a| a.result.is_ok())
        .count();
    s.commit().expect("admission validée");
    applied
}

fn state(server: &Shared) -> KeyState {
    client(server, BUREAU).key_state().unwrap()
}

/// Le service sert : le bureau écrit dans `home`, `reseau` dans son
/// dossier privé, et `system/version` est là.
fn serves(server: &Shared) {
    let mut bureau = client(server, BUREAU);
    let h = bureau.open(b"essai.txt", NEW).unwrap().handle;
    bureau.write(h, 0, b"servi").unwrap();
    bureau.close(h).unwrap();
    bureau.sync().unwrap();
    assert_eq!(content(&mut bureau, b"essai.txt"), b"servi");
    let mut reseau = client(server, RESEAU);
    let h = reseau.open(b".reseau", NEW).unwrap().handle;
    reseau.close(h).unwrap();
    reseau.sync().unwrap();
    let w = server.borrow();
    let w = w.volume().writer();
    let mut b = ardoise_core::Budget::new(1 << 20);
    let (sys, _) = w
        .resolve(b"system/version", &mut b)
        .expect("system/version");
    let mut buf = [0u8; 16];
    let n = w.read_at(sys, 0, &mut buf, &mut b).unwrap();
    assert_eq!(&buf[..n], env_version());
}

fn env_version() -> &'static [u8] {
    b"0.21.3"
}

/// Une partition en clair déjà servie, avec un fichier du bureau.
fn served_clear() -> MemDevice {
    let (server, origin) = boot(MemDevice::new(BLOCKS));
    assert_eq!(origin, Origin::Formatted);
    let mut bureau = client(&server, BUREAU);
    let h = bureau.open(b"avant.txt", NEW).unwrap().handle;
    bureau.write(h, 0, b"d'avant").unwrap();
    bureau.close(h).unwrap();
    bureau.sync().unwrap();
    drop(bureau);
    into_device(server)
}

fn into_device(server: Shared) -> MemDevice {
    Rc::try_unwrap(server)
        .ok()
        .unwrap()
        .into_inner()
        .into_volume()
        .into_writer()
        .into_device()
}

/// L'activation du service coupée après chaque étape : l'image que la
/// coupure laisse, étape par étape (chaque étape est vidée avant d'être
/// annoncée), puis l'image finale.
fn cut_images() -> Vec<(Activation, MemDevice)> {
    let mut w = FsWriter::mount(served_clear(), WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(5))).unwrap();
    let mut seen = Vec::new();
    w.reformat_encrypted_onto(PHRASE, 2_000, &system(), &mut |step, dev| {
        seen.push((step, dev.clone()));
    })
    .unwrap();
    assert_eq!(
        seen.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        Activation::ALL
    );
    seen
}

/// Verrouillé : le client des clés est admis, déverrouille ; la
/// réadmission (que la boucle d'`ardoised` fait) pose `home` et les
/// comptes, puis le service sert.
fn unlock_and_serve(server: &Shared) {
    client(server, BUREAU).unlock(false, PHRASE).unwrap();
    assert_eq!(
        server.borrow_mut().take_readmission(),
        Some(Readmission::Unlocked)
    );
    assert_eq!(
        admit(server),
        2,
        "home et reseau comptés après déverrouillage"
    );
    serves(server);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn after_a_cut_at_any_activation_step_the_next_boot_serves_the_partition() {
    for (step, image) in cut_images() {
        let (server, origin) = boot(image);
        match step {
            // L'ancien volume, intact : ses fichiers, en clair.
            Activation::Drawn => {
                assert_eq!((origin, state(&server)), (Origin::Mounted, KeyState::Clear));
                assert_eq!(
                    content(&mut client(&server, BUREAU), b"avant.txt"),
                    b"d'avant"
                );
                serves(&server);
            }
            // Partition vierge : reformatée en clair, comme promis.
            Activation::SuperblocksWiped | Activation::BlocksWiped => {
                assert_eq!(
                    (origin, state(&server)),
                    (Origin::Formatted, KeyState::Clear)
                );
                serves(&server);
            }
            // Volume neuf en clair, sans `home` : l'admission le fait.
            Activation::Built => {
                assert_eq!((origin, state(&server)), (Origin::Mounted, KeyState::Clear));
                serves(&server);
            }
            // Volume neuf chiffré, sans `home` : admis verrouillé, servi
            // une fois déverrouillé.
            Activation::Activated => {
                assert_eq!(
                    (origin, state(&server)),
                    (Origin::Mounted, KeyState::Locked)
                );
                // Pas encore de `home` : refusé, pas le service arrêté.
                refused(
                    client(&server, BUREAU).stat_path(b"essai.txt"),
                    ardoise_proto::Status::Denied,
                );
                unlock_and_serve(&server);
            }
        }
        // Et le démarrage d'après sert encore (rien de laissé à moitié).
        let (again, _) = boot(into_device(server));
        if state(&again) == KeyState::Locked {
            unlock_and_serve(&again);
        } else {
            serves(&again);
        }
    }
}

/// L'activation sans coupure, puis un redémarrage : verrouillé, admis
/// (le client des clés compris), déverrouillé, servi.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_activated_partition_is_admitted_locked_then_served_once_unlocked() {
    let (server, _) = boot(MemDevice::new(BLOCKS));
    client(&server, BUREAU).activate(PHRASE).unwrap();
    assert_eq!(
        server.borrow_mut().take_readmission(),
        Some(Readmission::Reformatted)
    );
    admit(&server);
    serves(&server);
    let (server, origin) = boot(into_device(server));
    assert_eq!(
        (origin, state(&server)),
        (Origin::Mounted, KeyState::Locked)
    );
    // Verrouillé, le bureau voit `home` refusé, pas le service arrêté.
    refused(
        client(&server, BUREAU).stat_path(b"essai.txt"),
        ardoise_proto::Status::Locked,
    );
    unlock_and_serve(&server);
}

/// Une image faite comme `ardoise mkfs --chiffre` : activée sans
/// admission, racine vide. Verrouillée, elle est admise sans quota
/// appliqué ; déverrouillée, la réadmission fait `home` et applique les
/// quotas (0.21.3 ; avant : servie sans quotas).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_mkfs_encrypted_image_gets_home_and_quotas_once_unlocked() {
    let mut dev = MemDevice::new(BLOCKS);
    let opts = BuildOptions {
        total_blocks: BLOCKS,
        uuid: [6; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(9))).unwrap();
    w.activate(PHRASE).unwrap();
    let (server, origin) = boot(w.into_device());
    assert_eq!(
        (origin, state(&server)),
        (Origin::Mounted, KeyState::Locked)
    );
    let table = parse_table(TABLE).unwrap();
    assert!(
        server
            .borrow_mut()
            .account(&table, 1_000)
            .iter()
            .all(|a| a.result.is_err()),
        "verrouillé : aucun compte chiffré ne se fait"
    );
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    assert_eq!(
        server.borrow_mut().take_readmission(),
        Some(Readmission::Unlocked)
    );
    assert_eq!(admit(&server), 2, "quotas appliqués après déverrouillage");
    let mut bureau = client(&server, BUREAU);
    let h = bureau.open(b"essai.txt", NEW).unwrap().handle;
    bureau.write(h, 0, b"servi").unwrap();
    bureau.close(h).unwrap();
    bureau.sync().unwrap();
}
