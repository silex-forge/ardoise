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

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, BuildOptions, EntropySource, FsWriter, IoError, MemDevice,
    RandomError, WriteOptions, build,
};
use ardoise_proto::{Error, KeyState, Old, RECOVERY_LEN, Status};
use ardoise_serve::{ArdoiseVolume, DERIVED, KeyNotice, Server, TableError, Volume, parse_table};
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
    s.allow_derive(0);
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
fn a_locked_volume_shows_no_name_and_no_content_of_home_or_private_folders() {
    let (server, key) = activated();
    write(&mut client(&server, RESEAU), b".reseau", b"maison:essai");
    write(&mut client(&server, BUREAU), b"lisible.txt", b"oui");
    // Redémarrage : verrouillé.
    let server = serve(device(server), 4);
    let mut bureau = client(&server, BUREAU);
    let mut reseau = client(&server, RESEAU);
    assert_eq!(bureau.key_state().unwrap(), KeyState::Locked);
    // `home` et les dossiers privés sont chiffrés, noms compris (0.21.0) :
    // ni lister, ni ouvrir, ni créer, ni retirer.
    for c in [&mut bureau, &mut reseau] {
        let dir = c.open(b"", ardoise_proto::OpenFlags::DIRECTORY).unwrap();
        refused(
            c.next_entry(dir.handle, b"", &mut [0; ardoise_proto::NAME_MAX]),
            Status::Locked,
        );
        c.close(dir.handle).unwrap();
        refused(c.open(b"neuf", NEW), Status::Locked);
    }
    refused(
        bureau.open(b"lisible.txt", ardoise_proto::OpenFlags::READ),
        Status::Locked,
    );
    refused(
        reseau.open(b".reseau", ardoise_proto::OpenFlags::READ),
        Status::Locked,
    );
    refused(bureau.remove(b"lisible.txt"), Status::Locked);
    // Mauvais secrets, puis la phrase.
    refused(bureau.unlock(false, OTHER), Status::BadSecret);
    refused(bureau.unlock(true, &[0; RECOVERY_LEN]), Status::BadSecret);
    bureau.unlock(false, PHRASE).unwrap();
    assert_eq!(bureau.key_state().unwrap(), KeyState::Unlocked);
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:essai");
    assert_eq!(content(&mut bureau, b"lisible.txt"), b"oui");
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
    // Reverrouillé, puis ouvert par la clé de secours.
    bureau.lock().unwrap();
    assert_eq!(bureau.key_state().unwrap(), KeyState::Locked);
    refused(
        reseau.open(b".reseau", ardoise_proto::OpenFlags::READ),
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
fn a_folder_with_encrypted_names_lists_every_name_once_through_the_client() {
    let (server, _) = activated();
    let mut bureau = client(&server, BUREAU);
    bureau.make_dir(b"photos").unwrap();
    let mut want: Vec<String> = (0..40).map(|i| format!("img-{i:03}.jpg")).collect();
    for name in &want {
        write(&mut bureau, format!("photos/{name}").as_bytes(), b"x");
    }
    // L'ordre est celui des hachages, pas celui des octets : le client
    // l'accepte, chaque nom vient une fois, et le tri revient à
    // l'affichage.
    let mut got = names(&mut bureau, b"photos");
    assert_eq!(got.len(), want.len());
    assert_ne!(got, want, "l'ordre des hachages n'est pas celui des noms");
    got.sort();
    want.sort();
    assert_eq!(got, want);
    // Retirer pendant un parcours : il continue sans rien rendre deux fois.
    let dir = bureau
        .open(b"photos", ardoise_proto::OpenFlags::DIRECTORY)
        .unwrap();
    let mut buf = [0; ardoise_proto::NAME_MAX];
    let e = bureau
        .next_entry(dir.handle, b"", &mut buf)
        .unwrap()
        .unwrap();
    let first = buf[..e.len].to_vec();
    bureau.remove(&[&b"photos/"[..], &first].concat()).unwrap();
    let mut seen = vec![first.clone()];
    let mut after = first;
    while let Some(e) = bureau.next_entry(dir.handle, &after, &mut buf).unwrap() {
        after = buf[..e.len].to_vec();
        assert!(!seen.contains(&after));
        seen.push(after.clone());
    }
    assert_eq!(seen.len(), want.len());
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
    assert_eq!(bureau.change_passphrase(PHRASE, OTHER), Ok(Old::Erased));
    let (second, left) = bureau.rotate(OTHER, PHRASE).unwrap();
    assert_eq!(left, Old::Erased);
    assert_ne!(first, second);
    drop(bureau);
    // Rien n'a contrarié ces opérations : rien à dire au journal.
    assert_eq!(server.borrow_mut().take_key_notice(), None);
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

/// Les tampons de la boucle qui ont porté un secret sont effacés après la
/// réponse (0.21.1, relecture A3) : la demande reçue (phrase) et la
/// réponse rendue (clé de secours) ; une demande ordinaire n'est pas
/// touchée. Ce que fait `ardoise-boucle` après chaque réponse, joué ici
/// avec le vrai service.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_buffers_that_carried_a_secret_are_wiped_after_the_reply() {
    use ardoise_proto::{DATA_MAX, Hidden, Request};
    use ardoise_serve::wipe_secrets;
    let (server, _) = activated();
    let mut s = server.borrow_mut();
    let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    // Une demande servie comme par la boucle : encodée dans `data`,
    // répondue dans `out`, puis effacée si elle le demande.
    let call = |s: &mut Server<_>, request: Request<'_>| {
        let mut data = [0u8; DATA_MAX];
        let mut out = [0u8; DATA_MAX];
        let (words, n) = request.encode(&mut data).unwrap();
        let (reply, len) = s.serve(BUREAU, words, &data[..n], 5, &mut out);
        assert_eq!(reply[0], 0, "{request:?}");
        let answer = out[..len].to_vec();
        let wiped = wipe_secrets(words, &mut data, &mut out);
        (wiped, data, out, answer)
    };
    let (wiped, data, out, _) = call(&mut s, Request::Lock);
    assert!(wiped && data.iter().all(|&b| b == 0) && out.iter().all(|&b| b == 0));
    let unlock = Request::Unlock {
        recovery: false,
        secret: Hidden(PHRASE),
    };
    let (wiped, data, _, _) = call(&mut s, unlock);
    assert!(wiped);
    assert!(!contains(&data, PHRASE), "phrase restée dans la demande");
    let rotate = Request::Rotate {
        current: Hidden(PHRASE),
        new: Hidden(OTHER),
    };
    let (wiped, data, out, key) = call(&mut s, rotate);
    assert_eq!(key.len(), RECOVERY_LEN);
    assert!(wiped);
    assert!(!contains(&data, PHRASE) && !contains(&data, OTHER));
    assert!(
        !contains(&out, &key),
        "clé de secours restée dans la réponse"
    );
    // Le `Debug` d'une réponse qui porte la clé ne la montre pas.
    let shown = format!("{:?}", ardoise_proto::Reply::Secret(Hidden(&key)));
    assert_eq!(shown, "Secret(Hidden(…))");
    // Une demande ordinaire : rien d'effacé.
    let (wiped, _, _, _) = call(&mut s, Request::Space);
    assert!(!wiped);
}

/// Relecture de Silex 0.46.0 (« Verrouiller maintenant » au bureau) : un
/// verrouillage au milieu d'une écriture valide ce qui a été accepté puis
/// oublie les clés (`Filesystem::lock`, `keys = None` : le trousseau est
/// détruit, chaque `Key32` d'Onyx effacé à sa destruction). La suite de
/// l'écriture est refusée, sans rien laisser à moitié ; rouvert par la
/// phrase, le fichier tient exactement ce qui avait été accepté.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_lock_in_the_middle_of_a_write_keeps_what_was_accepted_and_nothing_more() {
    let (server, _) = activated();
    let mut reseau = client(&server, RESEAU);
    let mut bureau = client(&server, BUREAU);
    let first = [0x11; 3000];
    let opened = reseau.open(b"suivi", NEW).unwrap();
    reseau.write(opened.handle, 0, &first).unwrap();
    // Verrouillé maintenant, l'écriture en attente validée d'abord.
    bureau.lock().unwrap();
    assert_eq!(bureau.key_state().unwrap(), KeyState::Locked);
    assert_eq!(
        server.borrow().volume().writer().key_state().ok(),
        Some(ardoise_core::KeyState::Locked)
    );
    refused(
        reseau.write(opened.handle, 3000, &[0x22; 3000]),
        Status::Locked,
    );
    refused(
        reseau.open(b"suivi", ardoise_proto::OpenFlags::READ),
        Status::Locked,
    );
    let _ = reseau.close(opened.handle);
    // Rouvert par la phrase : exactement la première part.
    bureau.unlock(false, PHRASE).unwrap();
    let _ = server.borrow_mut().take_readmission();
    assert_eq!(content(&mut reseau, b"suivi"), first);
    // Et après un redémarrage, relu de même.
    drop((reseau, bureau));
    let server = serve(device(server), 6);
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    assert_eq!(content(&mut client(&server, RESEAU), b"suivi"), first);
}

// ------------------------------------------------- relecture 0.21.7, M1

#[path = "../../ardoise-core/tests/common/forge.rs"]
mod forge;

/// Deux clients `prive`, deux clients `partage` : quatre dossiers privés.
const FOUR: &[u8] = b"9:bureau:partage+cles:1M/64;10:explorateur:partage:1M/64;\
14:reseau:prive:64K/16;15:reglages:prive:64K/16";
const EXPLORATEUR: u64 = 10;
const REGLAGES: u64 = 15;

/// Le résultat de chaque compte, par nom.
type Accounts = Vec<(String, Result<(), Status>)>;

/// L'admission d'`ardoised`, table `FOUR` ; rend le résultat de chaque
/// compte, par nom.
fn admit_four(server: &Shared) -> Accounts {
    admit_table(server, FOUR)
}

/// L'admission d'`ardoised` sous la table `table`.
fn admit_table(server: &Shared, table: &[u8]) -> Accounts {
    let table = parse_table(table).unwrap();
    let mut s = server.borrow_mut();
    s.allow_derive(0);
    for admission in &table {
        s.admit(admission, 5).unwrap();
    }
    let results = s
        .account(&table, 5)
        .into_iter()
        .map(|a| {
            (
                String::from_utf8_lossy(a.name).into_owned(),
                a.result.map(|_| ()),
            )
        })
        .collect();
    s.commit().unwrap();
    results
}

fn four(device: MemDevice, seed: u64) -> Shared {
    let mut w = FsWriter::mount(device, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(seed))).unwrap();
    Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(w))))
}

/// Le volume de M1 : activé, un secret dans chacun des quatre dossiers
/// privés, validé, éteint.
fn four_private_folders() -> MemDevice {
    let server = four(blank(), 1);
    admit_four(&server);
    client(&server, BUREAU).activate(PHRASE).unwrap();
    assert!(server.borrow_mut().take_reformatted());
    for (_, result) in admit_four(&server) {
        result.unwrap();
    }
    write(&mut client(&server, BUREAU), b"Bienvenue.txt", b"bonjour");
    write(&mut client(&server, RESEAU), b"secret", b"de reseau");
    write(&mut client(&server, REGLAGES), b"secret", b"de reglages");
    for caller in [BUREAU, EXPLORATEUR] {
        let tag = client(&server, caller).private(true).unwrap();
        write(&mut client(&server, tag), b"secret", b"du client partage");
    }
    device(server)
}

/// Échange, disque éteint, les objets que désignent `a` et `b` dans
/// `prive` (noms en clair, sommes recalculées).
fn swap_private(dev: &mut MemDevice, a: &[u8], b: &[u8]) {
    let fs = ardoise_core::Filesystem::mount(dev.clone()).unwrap();
    let budget = &mut ardoise_core::Budget::new(1 << 16);
    let (prive, _) = fs.resolve(b"prive", budget).unwrap();
    forge::forge_entries(dev, prive, |entries| {
        let at = |name: &[u8]| entries.iter().position(|e| e.name == name).unwrap();
        let (i, j) = (at(a), at(b));
        let (x, y) = (entries[i].object, entries[j].object);
        entries[i].object = y;
        entries[j].object = x;
    });
}

/// Redémarre sur `dev`, déverrouille, refait l'admission : le résultat de
/// chaque compte, et le serveur.
fn restarted(dev: MemDevice) -> (Shared, Accounts) {
    restarted_under(dev, FOUR)
}

/// [`restarted`] sous une autre table de clients.
fn restarted_under(dev: MemDevice, table: &[u8]) -> (Shared, Accounts) {
    // Les comptes se font au démarrage, verrouillé : les liens se
    // vérifient sans clé, et la réponse ne change pas une fois ouvert.
    let (server, locked, results) = restarted_twice(dev, table);
    assert_eq!(locked, results);
    (server, results)
}

/// Redémarre sur `dev` : les comptes de l'admission faite verrouillé, puis
/// ceux de la réadmission une fois déverrouillé (un compte refusé dont le
/// dossier est vide est retiré puis refait, neuf).
fn restarted_twice(dev: MemDevice, table: &[u8]) -> (Shared, Accounts, Accounts) {
    let server = four(dev, 5);
    let locked = admit_table(&server, table);
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    let results = admit_table(&server, table);
    (server, locked, results)
}

fn result_of(results: &[(String, Result<(), Status>)], name: &str) -> Result<(), Status> {
    results.iter().find(|(n, _)| n == name).unwrap().1
}

/// Sans falsification, le volume redémarre et chacun retrouve son secret.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn private_folders_survive_a_restart_each_with_its_owner() {
    let (server, results) = restarted(four_private_folders());
    for (name, result) in &results {
        assert_eq!(*result, Ok(()), "{name}");
    }
    assert_eq!(
        content(&mut client(&server, RESEAU), b"secret"),
        b"de reseau"
    );
    assert_eq!(
        content(&mut client(&server, REGLAGES), b"secret"),
        b"de reglages"
    );
}

/// M1 : les entrées `reseau` et `reglages` du dossier clair `prive` sont
/// échangées hors ligne. Chaque dossier est lié à son client : aucun des
/// deux comptes n'est accepté, personne ne lit le secret de l'autre.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn swapping_two_guarded_private_folders_offline_is_refused() {
    let mut dev = four_private_folders();
    swap_private(&mut dev, b"reseau", b"reglages");
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "reseau"), Err(Status::Corrupted));
    assert_eq!(result_of(&results, "reglages"), Err(Status::Corrupted));
    for caller in [RESEAU, REGLAGES] {
        assert!(
            client(&server, caller)
                .open(b"secret", ardoise_proto::OpenFlags::READ)
                .is_err()
        );
    }
}

/// M1, dans le compte commun : les dossiers privés de deux clients
/// `partage` ont le même domaine, donc la même clé ; l'échange est refusé
/// par le lien de chaque dossier à son client.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn swapping_two_private_folders_of_the_shared_account_offline_is_refused() {
    let mut dev = four_private_folders();
    swap_private(&mut dev, b"bureau", b"explorateur");
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "home"), Err(Status::Corrupted));
    for caller in [BUREAU, EXPLORATEUR] {
        assert!(client(&server, caller).private(false).is_err());
    }
}

/// M1, entre les deux sortes de comptes.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn swapping_a_guarded_folder_with_one_of_the_shared_account_is_refused() {
    let mut dev = four_private_folders();
    swap_private(&mut dev, b"reseau", b"explorateur");
    let (server, results) = restarted(dev);
    // Sous le nom de `reseau`, un dossier plein du compte commun : jugé
    // avant de rien écrire, il n'entre pas dans un compte gardé.
    assert_eq!(result_of(&results, "reseau"), Err(Status::InvalidMove));
    // Le compte commun trouve sous le nom d'`explorateur` un dossier plein
    // d'un autre domaine et ne l'en sort pas (M2) : ce client seul est
    // écarté (relecture de la 0.21.8, n2), `home` reste servi.
    assert_eq!(result_of(&results, "home"), Ok(()));
    assert!(client(&server, EXPLORATEUR).private(false).is_err());
    unreadable(&server, EXPLORATEUR, b"Bienvenue.txt");
    unreadable(&server, RESEAU, b"secret");
    assert_eq!(
        shared_secret(&server, BUREAU).unwrap(),
        b"du client partage"
    );
}

/// L'objet du dossier privé `name`, et son domaine.
fn private_dir(dev: &MemDevice, name: &[u8]) -> (u64, u32) {
    let fs = ardoise_core::Filesystem::mount(dev.clone()).unwrap();
    let budget = &mut ardoise_core::Budget::new(1 << 16);
    let path = [b"prive/".as_slice(), name].concat();
    let (dir, _) = fs.resolve(&path, budget).unwrap();
    (dir, forge::node(dev, dir).domain)
}

fn unreadable(server: &Shared, caller: u64, path: &[u8]) {
    assert!(
        client(server, caller)
            .open(path, ardoise_proto::OpenFlags::READ)
            .is_err(),
        "{caller} lit {}",
        String::from_utf8_lossy(path)
    );
}

/// Les noms du dossier que sert la poignée `tag`.
fn listing(server: &Shared, tag: u64) -> Result<Vec<Vec<u8>>, ()> {
    let mut c = client(server, tag);
    let dir = c
        .open(b"", ardoise_proto::OpenFlags::DIRECTORY)
        .map_err(|_| ())?
        .handle;
    let mut out = Vec::new();
    let mut name = [0; 255];
    let mut after = Vec::new();
    while let Some(entry) = c.next_entry(dir, &after, &mut name).map_err(|_| ())? {
        after = name[..entry.len].to_vec();
        out.push(after.clone());
    }
    Ok(out)
}

/// Le secret du dossier privé d'un client `partage`.
fn shared_secret(server: &Shared, caller: u64) -> Result<Vec<u8>, ()> {
    let tag = client(server, caller).private(false).map_err(|_| ())?;
    let mut c = client(server, tag);
    let opened = c
        .open(b"secret", ardoise_proto::OpenFlags::READ)
        .map_err(|_| ())?;
    let mut buf = vec![0; 64];
    let n = c.read(opened.handle, 0, &mut buf).map_err(|_| ())?;
    buf.truncate(n);
    Ok(buf)
}

/// Relecture de la 0.21.8, N1 : le propriétaire d'un compte vient du **nom**
/// du client, pas de son rang dans le manifeste, qui bouge d'une version du
/// système à l'autre. Même volume, un service ajouté avant, des rangs
/// décalés, un ordre changé : chacun retrouve son compte et son secret.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn accounts_follow_the_names_when_the_manifest_is_reordered() {
    const MOVED: &[u8] = b"16:reglages:prive:64K/16;3:horloge:prive:64K/16;\
9:bureau:partage+cles:1M/64;11:explorateur:partage:1M/64;15:reseau:prive:64K/16";
    // Verrouillé, le dossier du client neuf ne peut pas être fait scellé :
    // seul son compte attend la clé.
    let (server, locked, results) = restarted_twice(four_private_folders(), MOVED);
    for (name, result) in &locked {
        assert_eq!(result.is_ok(), name != "horloge", "{name}");
    }
    for (name, result) in &results {
        assert_eq!(*result, Ok(()), "{name}");
    }
    assert_eq!(content(&mut client(&server, 15), b"secret"), b"de reseau");
    assert_eq!(content(&mut client(&server, 16), b"secret"), b"de reglages");
    assert_eq!(shared_secret(&server, 11).unwrap(), b"du client partage");
    assert_eq!(
        shared_secret(&server, BUREAU).unwrap(),
        b"du client partage"
    );
}

/// Relecture de la 0.21.8, N2 : hors ligne, le propriétaire de deux comptes
/// gardés est remis à zéro et leurs dossiers sont vidés, pour en faire des
/// « comptes d'avant » que plus rien ne lie (l'échange de M1 passerait à la
/// visite suivante). Le volume sait, par la version de sa clé maîtresse,
/// que ses comptes sont liés : un compte chiffré sans propriétaire y est
/// refusé.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_bound_account_is_not_downgraded_to_an_account_from_before() {
    let mut dev = four_private_folders();
    let (reseau, d1) = private_dir(&dev, b"reseau");
    let (reglages, d2) = private_dir(&dev, b"reglages");
    forge::forge_domains(&mut dev, |list| {
        list[d1 as usize].application = 0;
        list[d2 as usize].application = 0;
    });
    forge::forge_empty(&mut dev, reseau);
    forge::forge_empty(&mut dev, reglages);
    // Le retrait du dossier vide d'un compte refusé est dit, pour le
    // journal du service (troisième relecture, m5).
    {
        let server = four(dev.clone(), 5);
        let table = parse_table(FOUR).unwrap();
        let mut s = server.borrow_mut();
        for admission in &table {
            s.admit(admission, 5).unwrap();
        }
        let said: Vec<(Vec<u8>, bool)> = s
            .account(&table, 5)
            .iter()
            .map(|a| (a.name.to_vec(), a.withdrawn))
            .collect();
        assert_eq!(
            said,
            [
                (b"home".to_vec(), false),
                (b"reseau".to_vec(), true),
                (b"reglages".to_vec(), true)
            ]
        );
    }
    let (server, locked, results) = restarted_twice(dev, FOUR);
    assert_eq!(result_of(&locked, "reseau"), Err(Status::Corrupted));
    assert_eq!(result_of(&locked, "reglages"), Err(Status::Corrupted));
    // Refusés, et vides : les deux dossiers sont retirés, puis refaits à
    // la réadmission dans des comptes **neufs et liés** (une suppression,
    // non couverte ; pas un compte d'avant).
    assert_eq!(result_of(&results, "reseau"), Ok(()));
    assert_eq!(result_of(&results, "reglages"), Ok(()));
    write(&mut client(&server, RESEAU), b"secret", b"ressaisi");
    write(&mut client(&server, REGLAGES), b"secret", b"autre");
    let mut dev = device(server);
    let list = forge::domains(&dev);
    for name in [b"reseau".as_slice(), b"reglages"] {
        let (_, domain) = private_dir(&dev, name);
        assert_ne!(list[domain as usize].application, 0);
    }
    // La seconde visite : l'échange de M1 est refusé comme sur un volume
    // jamais touché.
    swap_private(&mut dev, b"reseau", b"reglages");
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "reseau"), Err(Status::Corrupted));
    assert_eq!(result_of(&results, "reglages"), Err(Status::Corrupted));
    unreadable(&server, RESEAU, b"secret");
    unreadable(&server, REGLAGES, b"secret");
}

/// N2, la marque elle-même : la version de la clé maîtresse est liée à
/// chaque emplacement de la table des clés. La réécrire hors ligne pour
/// faire passer le volume pour un volume d'avant (avec les propriétaires
/// remis à zéro) donne un volume que ni la phrase ni rien n'ouvre : aucun
/// secret n'y sera jamais écrit.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_mark_of_bound_accounts_cannot_be_removed_offline() {
    let mut dev = four_private_folders();
    let (reseau, d1) = private_dir(&dev, b"reseau");
    forge::forge_keys(&mut dev, |table| {
        for slot in table.slots.iter_mut().flatten() {
            slot.version &= !ardoise_core::BOUND_KEY_VERSION;
        }
    });
    forge::forge_domains(&mut dev, |list| {
        for d in list.iter_mut().filter(|d| d.encrypted()) {
            d.key_version &= !ardoise_core::BOUND_KEY_VERSION;
        }
        list[d1 as usize].application = 0;
    });
    forge::forge_empty(&mut dev, reseau);
    let server = four(dev, 5);
    admit_four(&server);
    refused(
        client(&server, BUREAU).unlock(false, PHRASE),
        Status::BadSecret,
    );
    assert!(client(&server, RESEAU).open(b"secret", NEW).is_err());
}

/// Relecture de la 0.21.8, n1 : le nonce lié est public, l'attaquant peut
/// l'écrire lui-même. Deux dossiers du compte commun (même domaine, même
/// clé) sont échangés **et** chacun reçoit le nonce attendu pour l'autre
/// nom : le compte est accepté, mais les noms, scellés sous l'ancien nonce,
/// ne s'ouvrent plus. Personne ne lit le secret de l'autre.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_swap_with_the_expected_nonce_rewritten_opens_no_name() {
    let mut dev = four_private_folders();
    let (bureau, _) = private_dir(&dev, b"bureau");
    let (explorateur, _) = private_dir(&dev, b"explorateur");
    let w = FsWriter::mount(dev.clone(), WriteOptions::default()).unwrap();
    let to_explorateur = w.bound_nonce(bureau, b"explorateur").unwrap();
    let to_bureau = w.bound_nonce(explorateur, b"bureau").unwrap();
    drop(w);
    swap_private(&mut dev, b"bureau", b"explorateur");
    forge::forge_node(&mut dev, bureau, |n| n.object_nonce = Some(to_explorateur));
    forge::forge_node(&mut dev, explorateur, |n| n.object_nonce = Some(to_bureau));
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "home"), Ok(()));
    for caller in [BUREAU, EXPLORATEUR] {
        assert!(shared_secret(&server, caller).is_err(), "{caller}");
        let tag = client(&server, caller).private(false).unwrap();
        assert!(listing(&server, tag).is_err());
    }
}

/// n1 : deux dossiers gardés échangés, et le domaine écrit dans chaque
/// nœud remplacé par celui de l'autre client, pour passer le contrôle du
/// propriétaire. Le lien du dossier à son nom refuse.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_swap_with_the_domain_of_the_node_rewritten_is_refused() {
    let mut dev = four_private_folders();
    let (reseau, d1) = private_dir(&dev, b"reseau");
    let (reglages, d2) = private_dir(&dev, b"reglages");
    swap_private(&mut dev, b"reseau", b"reglages");
    forge::forge_node(&mut dev, reseau, |n| n.domain = d2);
    forge::forge_node(&mut dev, reglages, |n| n.domain = d1);
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "reseau"), Err(Status::Corrupted));
    assert_eq!(result_of(&results, "reglages"), Err(Status::Corrupted));
    unreadable(&server, RESEAU, b"secret");
    unreadable(&server, REGLAGES, b"secret");
}

/// n1 : l'entrée d'un client recopiée sous le nom d'un autre (deux noms,
/// un dossier) est refusée dès l'admission.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_private_folder_named_twice_is_refused_at_admission() {
    let mut dev = four_private_folders();
    let fs = ardoise_core::Filesystem::mount(dev.clone()).unwrap();
    let (prive, _) = fs
        .resolve(b"prive", &mut ardoise_core::Budget::new(1 << 16))
        .unwrap();
    let (reseau, _) = private_dir(&dev, b"reseau");
    forge::forge_entries(&mut dev, prive, |entries| {
        let twin = entries.iter_mut().find(|e| e.name == b"reglages").unwrap();
        twin.object = reseau;
    });
    let server = four(dev, 5);
    let table = parse_table(FOUR).unwrap();
    let mut s = server.borrow_mut();
    s.allow_derive(0);
    let admitted: Vec<bool> = table.iter().map(|a| s.admit(a, 5).is_ok()).collect();
    // bureau, explorateur, reseau passent ; reglages, second nom du même
    // dossier, non.
    assert_eq!(admitted, [true, true, true, false]);
}

/// n1, la limite dite, fixée pour qu'elle ne s'élargisse pas sans bruit :
/// deux dossiers du compte commun **vidés** puis échangés sont acceptés,
/// vides, et liés à nouveau. La suppression n'est pas couverte ; aucun
/// secret ne passe d'un client à l'autre.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn folders_emptied_then_swapped_are_accepted_empty() {
    let mut dev = four_private_folders();
    let (bureau, _) = private_dir(&dev, b"bureau");
    let (explorateur, _) = private_dir(&dev, b"explorateur");
    forge::forge_empty(&mut dev, bureau);
    forge::forge_empty(&mut dev, explorateur);
    swap_private(&mut dev, b"bureau", b"explorateur");
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "home"), Ok(()));
    for caller in [BUREAU, EXPLORATEUR] {
        assert!(shared_secret(&server, caller).is_err(), "{caller}");
        let tag = client(&server, caller).private(false).unwrap();
        assert!(listing(&server, tag).unwrap().is_empty());
    }
    // Le même échange entre deux comptes gardés reste refusé : la clé du
    // domaine dit à qui il est.
    let mut dev = four_private_folders();
    let (reseau, _) = private_dir(&dev, b"reseau");
    let (reglages, _) = private_dir(&dev, b"reglages");
    forge::forge_empty(&mut dev, reseau);
    forge::forge_empty(&mut dev, reglages);
    swap_private(&mut dev, b"reseau", b"reglages");
    let (server, locked, _) = restarted_twice(dev, FOUR);
    assert_eq!(result_of(&locked, "reseau"), Err(Status::Corrupted));
    assert_eq!(result_of(&locked, "reglages"), Err(Status::Corrupted));
    unreadable(&server, RESEAU, b"secret");
    unreadable(&server, REGLAGES, b"secret");
}

/// Relecture de la 0.21.8, n2 : un client passé de `prive` à `partage`
/// garde son dossier plein dans son ancien compte, qui ne peut pas entrer
/// dans le compte commun. Lui seul est écarté : `home` et les autres
/// clients `partage` sont servis.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_client_moved_to_the_shared_space_does_not_take_the_shared_account_down() {
    const MOVED: &[u8] = b"9:bureau:partage+cles:1M/64;10:explorateur:partage:1M/64;\
14:reseau:partage:64K/16;15:reglages:prive:64K/16";
    let (server, results) = restarted_under(four_private_folders(), MOVED);
    assert_eq!(result_of(&results, "home"), Ok(()));
    assert_eq!(result_of(&results, "reglages"), Ok(()));
    assert_eq!(
        content(&mut client(&server, BUREAU), b"Bienvenue.txt"),
        b"bonjour"
    );
    assert_eq!(
        shared_secret(&server, EXPLORATEUR).unwrap(),
        b"du client partage"
    );
    // `reseau` n'a ni `home` ni son ancien dossier.
    unreadable(&server, RESEAU, b"Bienvenue.txt");
    assert!(client(&server, RESEAU).private(false).is_err());
}

/// n2, l'autre sens : un client passé de `partage` à `prive` voit son
/// compte refusé, et **rien n'est écrit** : pas de domaine neuf laissé à
/// chaque démarrage.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_client_moved_to_the_private_space_leaves_no_domain_behind() {
    const MOVED: &[u8] = b"9:bureau:partage+cles:1M/64;10:explorateur:prive:64K/16;\
14:reseau:prive:64K/16;15:reglages:prive:64K/16";
    let dev = four_private_folders();
    let before = forge::domains(&dev).len();
    let (server, results) = restarted_under(dev, MOVED);
    assert_eq!(result_of(&results, "explorateur"), Err(Status::InvalidMove));
    assert_eq!(result_of(&results, "home"), Ok(()));
    assert_eq!(result_of(&results, "reseau"), Ok(()));
    let dev = device(server);
    assert_eq!(forge::domains(&dev).len(), before);
    let (server, _) = restarted_under(dev, MOVED);
    assert_eq!(forge::domains(&device(server)).len(), before);
}

/// Un volume **réellement fait par la 0.21.6** (`bfa5ae3`) : l'image
/// `fixtures/volume-0.21.6.img` a été écrite par le code de ce commit
/// (essai générateur gardé à côté, `volume-0.21.6.rs.txt` : activé, table
/// `FOUR`, un secret par dossier privé ; blocs non nuls seulement). Ses
/// comptes n'ont pas de propriétaire et ses dossiers ne sont liés à
/// personne : il se monte, se déverrouille et se lit sans migration, et
/// l'on y écrit encore. Il reste non lié (c'est dit : reformater).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_volume_made_by_0_21_6_is_served_without_migration() {
    let dev = made_by_0_21_6();
    let w = FsWriter::mount(dev.clone(), WriteOptions::default()).unwrap();
    assert!(!w.accounts_bound().unwrap());
    drop(w);
    assert!(
        forge::domains(&dev)
            .iter()
            .all(|d| d.application == 0 && d.key_version <= 1)
    );
    let (server, results) = restarted(dev);
    for (name, result) in &results {
        assert_eq!(*result, Ok(()), "{name}");
    }
    assert_eq!(
        content(&mut client(&server, BUREAU), b"Bienvenue.txt"),
        b"bonjour"
    );
    assert_eq!(
        content(&mut client(&server, RESEAU), b"secret"),
        b"de reseau"
    );
    assert_eq!(
        content(&mut client(&server, REGLAGES), b"secret"),
        b"de reglages"
    );
    for caller in [BUREAU, EXPLORATEUR] {
        assert_eq!(
            shared_secret(&server, caller).unwrap(),
            b"du client partage"
        );
    }
    write(
        &mut client(&server, RESEAU),
        b"neuf",
        b"ecrit par le code neuf",
    );
    let (server, results) = restarted(device(server));
    assert_eq!(result_of(&results, "reseau"), Ok(()));
    assert_eq!(
        content(&mut client(&server, RESEAU), b"neuf"),
        b"ecrit par le code neuf"
    );
    let w = FsWriter::mount(device(server), WriteOptions::default()).unwrap();
    assert!(!w.accounts_bound().unwrap());
}

/// Le volume de `fixtures/volume-0.21.6.img`, écrit par `bfa5ae3`.
fn made_by_0_21_6() -> MemDevice {
    let image = include_bytes!("fixtures/volume-0.21.6.img");
    let blocks = u32::from_le_bytes(image[..4].try_into().unwrap()) as usize;
    let mut bytes = vec![0u8; blocks * 4096];
    for record in image[4..].chunks_exact(4 + 4096) {
        let at = u32::from_le_bytes(record[..4].try_into().unwrap()) as usize * 4096;
        bytes[at..at + 4096].copy_from_slice(&record[4..]);
    }
    MemDevice::from_bytes(&bytes)
}

/// Troisième relecture, m1 : `home` est le nom sous lequel le compte commun
/// est lié ; un client `prive` de ce nom aurait son propriétaire et son
/// lien. `prive` est le dossier qui tient les dossiers privés. Aucun des
/// deux n'est un nom de client.
#[test]
fn no_client_is_named_like_the_shared_or_the_private_folder() {
    for table in [
        b"3:home:prive:64K/16".as_slice(),
        b"3:home:partage:64K/16",
        b"3:prive:prive:64K/16",
        b"9:bureau:partage:1M/64;3:home:prive:64K/16",
    ] {
        assert_eq!(
            parse_table(table).map(|_| ()),
            Err(TableError::Name),
            "{}",
            String::from_utf8_lossy(table)
        );
    }
}

/// Troisième relecture, M1 — la limite, fixée : l'image d'un volume
/// d'avant, remise sur le disque après un reformatage, s'ouvre sous **sa**
/// phrase et redonne un volume non lié. Qui a reformaté avec la même phrase
/// n'est donc pas protégé d'un attaquant qui avait copié le disque avant ;
/// avec une phrase nouvelle, l'ancienne image ne s'ouvre pas. Aucune garde
/// n'est possible à l'activation : elle n'a lieu que sur un volume en
/// clair (un volume déjà chiffré la refuse), l'ancienne table n'est plus
/// là pour y essayer la phrase.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_image_from_before_put_back_opens_only_under_its_own_phrase() {
    // La phrase neuve du volume reformaté n'ouvre pas l'ancienne image.
    let server = four(made_by_0_21_6(), 5);
    admit_four(&server);
    refused(
        client(&server, BUREAU).unlock(false, OTHER),
        Status::BadSecret,
    );
    // La même phrase, si : le volume d'avant revient, non lié.
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    refused(client(&server, BUREAU).activate(OTHER), Status::Exists);
    let w = FsWriter::mount(device(server), WriteOptions::default()).unwrap();
    assert!(!w.accounts_bound().unwrap());
}

/// La marque **ajoutée** hors ligne à un volume d'avant (pour faire refuser
/// tous ses comptes) : le déverrouillage échoue, comme pour la marque
/// retirée. Elle est liée à chaque emplacement de la table des clés.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_mark_of_bound_accounts_cannot_be_added_offline() {
    let mut dev = made_by_0_21_6();
    forge::forge_keys(&mut dev, |table| {
        for slot in table.slots.iter_mut().flatten() {
            slot.version |= ardoise_core::BOUND_KEY_VERSION;
        }
    });
    forge::forge_domains(&mut dev, |list| {
        for d in list.iter_mut().filter(|d| d.encrypted()) {
            d.key_version |= ardoise_core::BOUND_KEY_VERSION;
        }
    });
    let server = four(dev, 5);
    admit_four(&server);
    refused(
        client(&server, BUREAU).unlock(false, PHRASE),
        Status::BadSecret,
    );
}

/// Un volume d'avant change de phrase et tourne sa clé maîtresse : il reste
/// lisible, et reste **non lié** (la rotation ne pose pas la marque).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_volume_from_before_changes_phrase_and_rotates_and_stays_unbound() {
    let (server, _) = restarted(made_by_0_21_6());
    client(&server, BUREAU)
        .change_passphrase(PHRASE, OTHER)
        .unwrap();
    client(&server, BUREAU).rotate(OTHER, PHRASE).unwrap();
    client(&server, BUREAU).sync().unwrap();
    let dev = device(server);
    let w = FsWriter::mount(dev.clone(), WriteOptions::default()).unwrap();
    assert!(!w.accounts_bound().unwrap());
    drop(w);
    let (server, results) = restarted(dev);
    for (name, result) in &results {
        assert_eq!(*result, Ok(()), "{name}");
    }
    assert_eq!(
        content(&mut client(&server, RESEAU), b"secret"),
        b"de reseau"
    );
    assert_eq!(
        shared_secret(&server, BUREAU).unwrap(),
        b"du client partage"
    );
}

/// Un client **ajouté** sur un volume d'avant reçoit un compte lié (son
/// domaine a un propriétaire, son dossier est lié à son nom). La limite
/// dite, fixée ici : sur ce volume, on peut lui substituer hors ligne le
/// dossier d'un compte d'avant, accepté — personne n'y est protégé de
/// l'échange avant le reformatage.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_client_added_on_a_volume_from_before_is_bound_but_not_protected() {
    const MORE: &[u8] = b"9:bureau:partage+cles:1M/64;10:explorateur:partage:1M/64;\
14:reseau:prive:64K/16;15:reglages:prive:64K/16;16:horloge:prive:64K/16";
    let (server, _, results) = restarted_twice(made_by_0_21_6(), MORE);
    assert_eq!(result_of(&results, "horloge"), Ok(()));
    write(&mut client(&server, 16), b"secret", b"de horloge");
    let mut dev = device(server);
    let (horloge, domain) = private_dir(&dev, b"horloge");
    assert_ne!(forge::domains(&dev)[domain as usize].application, 0);
    let w = FsWriter::mount(dev.clone(), WriteOptions::default()).unwrap();
    assert!(
        w.names_bound(horloge, b"horloge", &mut ardoise_core::Budget::new(64))
            .unwrap()
    );
    drop(w);
    // La limite : le dossier d'avant de `reseau` sous le nom d'`horloge`.
    swap_private(&mut dev, b"horloge", b"reseau");
    let (server, _, results) = restarted_twice(dev, MORE);
    assert_eq!(result_of(&results, "horloge"), Ok(()));
    assert_eq!(content(&mut client(&server, 16), b"secret"), b"de reseau");
    // L'inverse est refusé : le dossier lié d'`horloge` n'est pas à `reseau`.
    assert_eq!(result_of(&results, "reseau"), Err(Status::Corrupted));
}

/// `detache`, pour ce à quoi il sert : deux comptes refusés pour de bon
/// (dossiers pleins échangés) ; hors ligne et **sans clé**, les deux
/// entrées du dossier clair `prive` sont retirées ; au redémarrage chaque
/// client retrouve un dossier neuf, vide et lié.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn detaching_the_entries_of_refused_accounts_lets_the_service_start_anew() {
    let mut dev = four_private_folders();
    swap_private(&mut dev, b"reseau", b"reglages");
    let (server, results) = restarted(dev);
    assert_eq!(result_of(&results, "reseau"), Err(Status::Corrupted));
    let mut w = FsWriter::mount(device(server), WriteOptions::default()).unwrap();
    let b = &mut ardoise_core::Budget::new(1 << 16);
    let (prive, _) = w.lookup(ardoise_format::OBJ_ROOT, b"prive", b).unwrap();
    w.detach(prive, b"reseau", b).unwrap();
    w.detach(prive, b"reglages", b).unwrap();
    w.sync().unwrap();
    let (server, _, results) = restarted_twice(w.into_device(), FOUR);
    assert_eq!(result_of(&results, "reseau"), Ok(()));
    assert_eq!(result_of(&results, "reglages"), Ok(()));
    unreadable(&server, RESEAU, b"secret");
    write(&mut client(&server, RESEAU), b"secret", b"neuf");
    assert_eq!(content(&mut client(&server, RESEAU), b"secret"), b"neuf");
}

/// Disque qui refuse les écritures et vidages de rang `from..from + len`
/// (comptés ensemble).
struct Refusing {
    inner: MemDevice,
    ops: Rc<Cell<u32>>,
    from: Rc<Cell<u32>>,
    len: u32,
}

impl Refusing {
    fn op(&self) -> Result<(), IoError> {
        let n = self.ops.get();
        self.ops.set(n + 1);
        let from = self.from.get();
        if n >= from && n - from < self.len {
            Err(IoError)
        } else {
            Ok(())
        }
    }
}

impl BlockDevice for Refusing {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut [u8; 4096]) -> Result<(), IoError> {
        self.inner.read_block(index, buf)
    }
}

impl BlockDeviceMut for Refusing {
    fn write_block(&mut self, index: u64, buf: &[u8; 4096]) -> Result<(), IoError> {
        self.op()?;
        self.inner.write_block(index, buf)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.op()?;
        self.inner.flush()
    }
}

/// Le service sur `base`, dont le disque refusera, à partir de la demande
/// de clés qui vient, les opérations `k..k + len` ; fait la demande, rend
/// sa réponse (la clé de secours tue), ce que le service a à dire au
/// journal, et le nombre d'opérations que la demande a coûté au disque.
fn thwarted(
    base: &MemDevice,
    rotation: bool,
    k: u32,
    len: u32,
) -> (Result<Old, Error<()>>, Option<KeyNotice>, u32, bool) {
    let ops = Rc::new(Cell::new(0));
    let from = Rc::new(Cell::new(u32::MAX));
    let dev = Refusing {
        inner: base.clone(),
        ops: Rc::clone(&ops),
        from: Rc::clone(&from),
        len,
    };
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(6))).unwrap();
    let server = Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(w))));
    {
        let table = parse_table(TABLE).unwrap();
        let mut s = server.borrow_mut();
        for admission in &table {
            s.admit(admission, 5).unwrap();
        }
        s.commit().unwrap();
    }
    let start = ops.get();
    from.set(start.saturating_add(k));
    let mut bureau = client(&server, BUREAU);
    let r = if rotation {
        bureau.rotate(PHRASE, OTHER).map(|(key, left)| {
            assert_ne!(key, [0; RECOVERY_LEN]);
            left
        })
    } else {
        bureau.change_passphrase(PHRASE, OTHER)
    };
    let cost = ops.get() - start;
    let notice = server.borrow_mut().take_key_notice();
    assert_eq!(server.borrow_mut().take_key_notice(), None, "dit une fois");
    // Le service écrit-il encore ? Plus après un refus du disque.
    let writes = !server.borrow().volume().read_only();
    (r, notice, cost, writes)
}

/// Relecture de la 0.22.0, M1 : ce qu'une opération de clés contrariée
/// par le disque répond au client, le service le dit aussi à son journal
/// — et il ne dit rien quand rien ne l'a contrariée. Chaque écriture et
/// chaque vidage de l'opération est refusé à son tour, une fois puis pour
/// de bon.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_key_change_the_disk_thwarts_is_told_to_the_client_and_to_the_journal() {
    let (server, _) = activated();
    client(&server, BUREAU).sync().unwrap();
    let base = device(server);
    for rotation in [false, true] {
        let (r, notice, total, writes) = thwarted(&base, rotation, u32::MAX, 0);
        assert_eq!((r, notice, writes), (Ok(Old::Erased), None, true));
        let mut seen = BTreeMap::new();
        // La rotation : seulement le refus définitif (le changement de
        // phrase a fait les deux).
        for len in if rotation {
            vec![u32::MAX]
        } else {
            vec![1, u32::MAX]
        } {
            for k in 0..total {
                let (r, notice, _, writes) = thwarted(&base, rotation, k, len);
                assert!(!writes, "rotation {rotation}, refus {k} : lecture seule");
                let expected = match r {
                    // Seconde relecture, n5 : le service n'écrit plus, et
                    // le client a reçu une réussite entière.
                    Ok(Old::Erased) => Some(KeyNotice::ReadOnly),
                    Ok(Old::Left) => Some(KeyNotice::OldSecretLeft),
                    // Une rotation rend alors sa clé de secours ; un
                    // changement de phrase n'a rien à rendre.
                    Ok(Old::Unsettled) if rotation => Some(KeyNotice::Unsettled),
                    Err(Error::Refused(Status::Unsettled)) if !rotation => {
                        Some(KeyNotice::Unsettled)
                    }
                    Err(Error::Refused(Status::Io)) => Some(KeyNotice::NotDone),
                    other => {
                        panic!("rotation {rotation}, refus {k} : réponse inattendue {other:?}")
                    }
                };
                assert_eq!(notice, expected, "rotation {rotation}, refus {k} ({len})");
                *seen.entry(format!("{notice:?}")).or_insert(0u32) += 1;
            }
        }
        for notice in [
            "Some(OldSecretLeft)",
            "Some(Unsettled)",
            "Some(NotDone)",
            "Some(ReadOnly)",
        ] {
            assert!(seen.contains_key(notice), "rotation {rotation} : {seen:?}");
        }
    }
    // Les lignes du journal : courtes (120 octets au plus pour le noyau),
    // distinctes, sans rien d'une phrase.
    let lines = [
        KeyNotice::OldSecretLeft.line(),
        KeyNotice::Unsettled.line(),
        KeyNotice::NotDone.line(),
        KeyNotice::ReadOnly.line(),
    ];
    for (i, line) in lines.iter().enumerate() {
        assert!(line.len() <= 100 && line.is_ascii());
        assert!(lines.iter().skip(i + 1).all(|other| other != line));
    }
}

/// Un refus ordinaire (mauvais secret) ne va pas au journal : un client
/// qui se trompe de phrase ne le remplit pas.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_wrong_secret_is_not_written_to_the_journal() {
    let (server, _) = activated();
    refused(
        client(&server, BUREAU).change_passphrase(OTHER, PHRASE),
        Status::BadSecret,
    );
    refused(
        client(&server, BUREAU).rotate(OTHER, PHRASE),
        Status::BadSecret,
    );
    assert_eq!(server.borrow_mut().take_key_notice(), None);
}

/// Relecture de la 0.22.0, m3 : un arbre en cours de vidage dans un
/// dossier chiffré, puis le volume reverrouillé. L'arbre reste retenu
/// (verrouillé, rien ne s'y lit) et son vidage reprend au déverrouillage ;
/// avant, le premier refus le faisait sortir de la file, et il attendait
/// un listage de son dossier.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_lock_keeps_the_trees_being_emptied_until_the_unlock() {
    let (server, _) = activated();
    let mut bureau = client(&server, BUREAU);
    bureau.sync().unwrap();
    let before = bureau.space().unwrap();
    // Quarante niveaux : plus d'une part de vidage (64 pas).
    let mut path = String::from("t");
    bureau.make_dir(path.as_bytes()).unwrap();
    for _ in 0..40 {
        path.push_str("/d");
        bureau.make_dir(path.as_bytes()).unwrap();
    }
    bureau.sync().unwrap();
    bureau.remove_tree(b"t").unwrap();
    assert_eq!(server.borrow().pending_trees(), 1);
    bureau.lock().unwrap();
    for _ in 0..3 {
        assert_eq!(bureau.key_state(), Ok(KeyState::Locked));
        assert_eq!(
            server.borrow().pending_trees(),
            1,
            "verrouillé, l'arbre attend"
        );
    }
    bureau.unlock(false, PHRASE).unwrap();
    admit(&server);
    for _ in 0..8 {
        bureau.sync().unwrap();
    }
    assert_eq!(server.borrow().pending_trees(), 0);
    let after = bureau.space().unwrap();
    assert!(
        after.used == before.used && after.objects == before.objects,
        "{before:?} → {after:?}"
    );
}
