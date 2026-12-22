//! Les clés au service (0.19.0) : seul le client des clés de la table
//! (`+cles`) active, déverrouille, change la phrase et tourne la clé
//! maîtresse ; activer reformate et l'admission se refait ; un volume
//! chiffré et verrouillé sert ce qui est en clair et refuse le reste.
//! Phrases d'essai publiques, aléa fixé.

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
    BuildOptions, EntropySource, FsWriter, MemDevice, RandomError, WriteOptions, build,
};
use ardoise_proto::{KeyState, RECOVERY_LEN, Status};
use ardoise_serve::{ArdoiseVolume, DERIVED, Server, TableError, parse_table};
use common::*;

const TABLE: &[u8] = b"9:bureau:partage+cles:1M/64;14:reseau:prive:64K/16";
const BUREAU: u64 = 9;
const RESEAU: u64 = 14;
const PHRASE: &[u8] = b"phrase d'essai du service";
const OTHER: &[u8] = b"seconde phrase d'essai";

/// SplitMix64 à graine fixée.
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

fn serve(device: MemDevice, seed: u64) -> Shared {
    let mut w = FsWriter::mount(device, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(seed))).unwrap();
    let server = Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(w))));
    admit(&server);
    server
}

/// Ce que fait `ardoised` au démarrage, et après un reformatage.
fn admit(server: &Shared) {
    let table = parse_table(TABLE).unwrap();
    let mut s = server.borrow_mut();
    s.allow_derive();
    for admission in &table {
        s.admit(admission, 5).unwrap();
    }
    for accounted in s.account(&table, 5) {
        accounted.result.unwrap();
    }
    s.commit().unwrap();
}

fn blank() -> MemDevice {
    let mut device = MemDevice::new(2048);
    let opts = BuildOptions {
        total_blocks: 2048,
        uuid: [3; 16],
        time: 1,
        reserved_blocks: None,
    };
    // Comme le volume neuf d'`ardoised` : `home` et un fichier d'accueil.
    build(
        &mut device,
        &tree(&[("home/Bienvenue.txt", b"bonjour")]),
        &opts,
    )
    .unwrap();
    device
}

fn device(server: Shared) -> MemDevice {
    Rc::try_unwrap(server)
        .ok()
        .unwrap()
        .into_inner()
        .into_volume()
        .into_writer()
        .into_device()
}

fn write(c: &mut Client<Loop>, path: &[u8], data: &[u8]) {
    let h = c.open(path, NEW).unwrap().handle;
    c.write(h, 0, data).unwrap();
    c.close(h).unwrap();
    c.sync().unwrap();
}

/// Active : le volume est reformaté, l'admission refaite.
fn activated() -> (Shared, [u8; RECOVERY_LEN]) {
    let server = serve(blank(), 1);
    let key = client(&server, BUREAU).activate(PHRASE).unwrap();
    assert!(server.borrow_mut().take_reformatted());
    admit(&server);
    (server, key)
}

use ardoise_proto::Client;

#[test]
fn the_table_names_at_most_one_key_client() {
    let table = parse_table(TABLE).unwrap();
    assert!(table[0].keys);
    assert!(!table[1].keys);
    assert!(parse_table(b"1:a:prive+cles:4K/1").unwrap()[0].keys);
    assert_eq!(
        parse_table(b"1:a:prive+cles:4K/1;2:b:partage+cles:4K/1"),
        Err(TableError::Keys)
    );
    assert_eq!(parse_table(b"1:a:+cles:4K/1"), Err(TableError::Space));
    assert_eq!(
        parse_table("1:a:prive+clés:4K/1".as_bytes()),
        Err(TableError::Space)
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn only_the_key_client_speaks_of_keys() {
    let server = serve(blank(), 2);
    assert_eq!(
        client(&server, BUREAU).key_state().unwrap(),
        KeyState::Clear
    );
    let mut reseau = client(&server, RESEAU);
    refused(reseau.key_state(), Status::Denied);
    refused(reseau.activate(PHRASE), Status::Denied);
    refused(reseau.unlock(false, PHRASE), Status::Denied);
    refused(reseau.lock(), Status::Denied);
    // Une poignée dérivée du client des clés n'en hérite pas.
    let tag = client(&server, BUREAU).derive(b"", false).unwrap();
    assert_ne!(tag & DERIVED, 0);
    refused(client(&server, tag).key_state(), Status::Denied);
    refused(client(&server, tag).activate(PHRASE), Status::Denied);
    // Un appelant inconnu non plus.
    refused(client(&server, 77).key_state(), Status::Denied);
    // Sur un volume en clair, rien à déverrouiller.
    refused(
        client(&server, BUREAU).unlock(false, PHRASE),
        Status::Unsupported,
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn activation_reformats_then_private_folders_are_encrypted() {
    let server = serve(blank(), 3);
    write(&mut client(&server, BUREAU), b"ancien.txt", b"en clair");
    let key = client(&server, BUREAU).activate(PHRASE).unwrap();
    assert_eq!(key.len(), RECOVERY_LEN);
    // Tout ce qui désignait l'ancien volume est oublié.
    assert!(server.borrow_mut().take_reformatted());
    assert!(!server.borrow_mut().take_reformatted());
    refused(client(&server, RESEAU).stat_path(b""), Status::Denied);
    admit(&server);
    let mut bureau = client(&server, BUREAU);
    assert_eq!(bureau.key_state().unwrap(), KeyState::Unlocked);
    refused(bureau.stat_path(b"ancien.txt"), Status::NotFound);
    // Une seconde activation est refusée sans rien oublier.
    refused(bureau.activate(PHRASE), Status::Exists);
    assert!(!server.borrow_mut().take_reformatted());
    drop(bureau);
    // Le dossier privé de `reseau` est chiffré : sa phrase témoin
    // n'apparaît pas dans l'image.
    let witness = b"temoin:9f3c1a77e2d84b06";
    write(&mut client(&server, RESEAU), b".reseau", witness);
    assert_eq!(content(&mut client(&server, RESEAU), b".reseau"), witness);
    let image = device(server).to_bytes();
    assert!(!image.windows(witness.len()).any(|w| w == witness));
    assert!(!image.windows(PHRASE.len()).any(|w| w == PHRASE));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_locked_volume_serves_home_and_refuses_private_content() {
    let (server, key) = activated();
    write(&mut client(&server, RESEAU), b".reseau", b"maison:essai");
    write(&mut client(&server, BUREAU), b"lisible.txt", b"oui");
    // Redémarrage : verrouillé.
    let server = serve(device(server), 4);
    let mut bureau = client(&server, BUREAU);
    let mut reseau = client(&server, RESEAU);
    assert_eq!(bureau.key_state().unwrap(), KeyState::Locked);
    assert_eq!(content(&mut bureau, b"lisible.txt"), b"oui");
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
    let h = reseau.open(b".reseau", ardoise_proto::OpenFlags::READ);
    let h = h.unwrap().handle;
    refused(reseau.read(h, 0, &mut [0; 16]), Status::Locked);
    reseau.close(h).unwrap();
    refused(reseau.open(b"neuf", NEW), Status::Locked);
    // Mauvais secrets, puis la phrase.
    refused(bureau.unlock(false, OTHER), Status::BadSecret);
    refused(bureau.unlock(true, &[0; RECOVERY_LEN]), Status::BadSecret);
    bureau.unlock(false, PHRASE).unwrap();
    assert_eq!(bureau.key_state().unwrap(), KeyState::Unlocked);
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:essai");
    // Reverrouillé, puis ouvert par la clé de secours.
    bureau.lock().unwrap();
    assert_eq!(bureau.key_state().unwrap(), KeyState::Locked);
    let h = reseau.open(b".reseau", ardoise_proto::OpenFlags::READ);
    refused(
        reseau.read(h.unwrap().handle, 0, &mut [0; 4]),
        Status::Locked,
    );
    bureau.unlock(true, &key).unwrap();
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:essai");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn phrase_change_and_rotation_go_through_the_key_client() {
    let (server, first) = activated();
    write(&mut client(&server, RESEAU), b".reseau", b"maison:essai");
    let mut bureau = client(&server, BUREAU);
    refused(bureau.change_passphrase(OTHER, PHRASE), Status::BadSecret);
    bureau.change_passphrase(PHRASE, OTHER).unwrap();
    let second = bureau.rotate(OTHER, PHRASE).unwrap();
    assert_ne!(first, second);
    drop(bureau);
    let server = serve(device(server), 5);
    let mut bureau = client(&server, BUREAU);
    refused(bureau.unlock(true, &first), Status::BadSecret);
    refused(bureau.unlock(false, OTHER), Status::BadSecret);
    bureau.unlock(true, &second).unwrap();
    assert_eq!(
        content(&mut client(&server, RESEAU), b".reseau"),
        b"maison:essai"
    );
}
