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
    let table = parse_table(FOUR).unwrap();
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
    let server = four(dev, 5);
    // Les comptes se font au démarrage, verrouillé : les liens se
    // vérifient sans clé, et la réponse ne change pas une fois ouvert.
    let locked = admit_four(&server);
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    let results = admit_four(&server);
    assert_eq!(locked, results);
    (server, results)
}

fn result_of(results: &[(String, Result<(), Status>)], name: &str) -> Result<(), Status> {
    results.iter().find(|(n, _)| n == name).unwrap().1
}

/// Sans falsification, le volume redémarre et chacun retrouve son secret.
#[test]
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
fn swapping_a_guarded_folder_with_one_of_the_shared_account_is_refused() {
    let mut dev = four_private_folders();
    swap_private(&mut dev, b"reseau", b"explorateur");
    let (_, results) = restarted(dev);
    assert_eq!(result_of(&results, "reseau"), Err(Status::Corrupted));
    // Le compte commun trouve le dossier de `reseau` dans un autre
    // domaine et ne l'en sort pas (M2) : refusé avant même le lien.
    assert_eq!(result_of(&results, "home"), Err(Status::InvalidMove));
}

/// Un compte d'avant la 0.21.8 (propriétaire zéro, dossier au nonce tiré de
/// l'aléa, déjà plein) n'est lié à personne : il est servi comme avant,
/// sans migration, et son client retrouve ses fichiers.
#[test]
fn an_account_from_before_is_served_unbound() {
    use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};
    let budget = &mut ardoise_core::Budget::new(1 << 16);
    let mut w = FsWriter::mount(blank(), WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(2))).unwrap();
    w.activate(PHRASE).unwrap();
    let prive = w
        .create(OBJ_ROOT, b"prive", ObjectKind::Directory, budget)
        .unwrap();
    let reseau = w
        .create(prive, b"reseau", ObjectKind::Directory, budget)
        .unwrap();
    let old = w
        .create_encrypted_domain(u64::MAX, 0, 0, DomainKind::Config)
        .unwrap();
    w.set_domain(reseau, old, budget).unwrap();
    let file = w
        .create(reseau, b".reseau", ObjectKind::File, budget)
        .unwrap();
    w.write_at(file, 0, b"maison:essai", budget).unwrap();
    w.sync().unwrap();
    assert!(!w.names_bound(reseau, b"reseau", budget).unwrap());

    let server = four(w.into_device(), 5);
    admit_four(&server);
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    let results = admit_four(&server);
    assert_eq!(result_of(&results, "reseau"), Ok(()));
    assert_eq!(
        content(&mut client(&server, RESEAU), b".reseau"),
        b"maison:essai"
    );
}
