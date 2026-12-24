//! Une activation coupée à chacune de ses cinq étapes, puis le démarrage
//! suivant d'`ardoised` refait par ses vraies pièces (0.21.3) : la
//! partition prise par `claim` d'`ardoise-disk`, le volume servi par
//! `Server`, la table des clients admise comme le fait le service. Après
//! chaque coupure, le démarrage sert la partition ; verrouillée, elle
//! admet le client des clés, qui déverrouille, et la réadmission pose ce
//! qui manquait (`home`, comptes et quotas). Phrases d'essai publiques,
//! aléa fixé.
//!
//! 0.21.4 (relecture de la 0.21.3) : une coupure après **chaque** vidage
//! du disque pendant l'activation et la réadmission, puis un démarrage
//! avec ou sans aléa, verrouillé puis déverrouillé ; à chaque fois, chaque
//! client écrit un motif reconnaissable par chacun de ses chemins, et le
//! motif est cherché dans l'image brute : sur un volume dont le
//! chiffrement est activé, jamais en clair.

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
use std::rc::Rc;

use ardoise_core::{
    Activation, BlockDevice, BlockDeviceMut, BuildOptions, Dir, EntropySource, Entry, FsWriter,
    IoError, MemDevice, RandomError, WriteOptions, build,
};
use ardoise_disk::{Fresh, Origin, claim};
use ardoise_format::Block;
use ardoise_proto::{Client, DATA_MAX, KeyState, Link, Status, Words};
use ardoise_serve::{ArdoiseVolume, GrantError, Readmission, ReadmitError, Server, parse_table};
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
    tree(&[("system/version", b"0.21.6")])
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
    boot_on(dev, true)
}

/// Le démarrage, sur tout disque, avec ou sans source d'aléa (le service
/// démarre sans : il n'en a besoin que pour chiffrer).
fn boot_on<D: BlockDeviceMut>(dev: D, entropy: bool) -> (Shared<D>, Origin) {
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
    if entropy {
        w.set_entropy(Box::new(Fixed(77))).unwrap();
    }
    let server = Server::new(ArdoiseVolume::new(w).formatting_onto(system));
    let server = Rc::new(RefCell::new(server));
    admit(&server);
    (server, origin)
}

/// L'admission d'`ardoised` (`admit` de `main.rs`) : chaque client admis
/// (un refus arrête le service pour de bon), comptes, validation. Rend
/// les comptes appliqués.
fn admit<D: BlockDeviceMut>(server: &Shared<D>) -> usize {
    admit_server(&mut server.borrow_mut())
}

/// La même admission, sur le serveur lui-même (la boucle la fait ainsi,
/// avant de répondre).
fn admit_server<D: BlockDeviceMut>(s: &mut Server<ArdoiseVolume<D>>) -> usize {
    let table = parse_table(TABLE).unwrap();
    s.allow_derive(0);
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

fn state<D: BlockDeviceMut>(server: &Shared<D>) -> KeyState {
    client(server, BUREAU).key_state().unwrap()
}

/// Le service sert : le bureau écrit dans `home`, `reseau` dans son
/// dossier privé, et `system/version` est là.
fn serves<D: BlockDeviceMut>(server: &Shared<D>) {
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
    b"0.21.6"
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

fn into_device<D: BlockDeviceMut>(server: Shared<D>) -> D {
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

/// Un disque en mémoire qui garde l'image de chaque vidage : une coupure
/// juste après ce vidage laisse cette image.
struct Recording {
    dev: MemDevice,
    flushes: Rc<RefCell<Vec<MemDevice>>>,
    on: Rc<Cell<bool>>,
}

impl BlockDevice for Recording {
    fn block_count(&self) -> u64 {
        self.dev.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.dev.read_block(index, buf)
    }
}

impl BlockDeviceMut for Recording {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        self.dev.write_block(index, data)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.dev.flush()?;
        if self.on.get() {
            self.flushes.borrow_mut().push(self.dev.clone());
        }
        Ok(())
    }
}

/// La réadmission que la boucle d'`ardoised` fait quand la demande
/// l'appelle (activation, déverrouillage).
fn readmit<D: BlockDeviceMut>(server: &Shared<D>) {
    let why = server.borrow_mut().take_readmission();
    if why.is_some() {
        admit(server);
    }
}

/// Le motif d'un chemin : reconnaissable, long de plusieurs blocs.
fn mark(path: &str) -> Vec<u8> {
    format!("MOTIF-EN-CLAIR<{path}>").repeat(400).into_bytes()
}

/// Les chemins par lesquels un client écrit : `home` du bureau, le
/// dossier privé du bureau par sa poignée, celui de `reseau` (sa racine).
const PATHS: [&str; 3] = ["bureau/home", "bureau/prive", "reseau/prive"];

/// Chaque client écrit le motif `round` par chacun de ses chemins ; rend
/// ceux qui ont été acceptés (écrits et validés).
fn write_everywhere<D: BlockDeviceMut>(server: &Shared<D>, round: &str) -> Vec<String> {
    let mut accepted = Vec::new();
    for path in PATHS {
        let caller = match path {
            "bureau/home" => Some(BUREAU),
            "bureau/prive" => client(server, BUREAU).private(true).ok(),
            _ => Some(RESEAU),
        };
        let Some(caller) = caller else { continue };
        let name = name_of(round, path);
        let mut c = client(server, caller);
        let Ok(opened) = c.open(name.as_bytes(), NEW) else {
            continue;
        };
        let full = format!("{round}:{path}");
        let written = c.write(opened.handle, 0, &mark(&full)).is_ok();
        let _ = c.close(opened.handle);
        if written && c.sync().is_ok() {
            accepted.push(full);
        }
    }
    accepted
}

/// Le nom du fichier que `round` écrit par `path` : reconnaissable aussi.
fn name_of(round: &str, path: &str) -> String {
    format!("{round}-{}.txt", path.replace('/', "-"))
}

/// Les motifs et les noms de fichiers de `rounds` que l'image brute tient
/// en clair (les noms aussi : relecture de la 0.21.4, m5). Les noms des
/// dossiers de [`PATHS`] ne sont pas cherchés : `home` (entrée de la
/// racine), `prive` et les noms des clients sous `prive` sont en clair par
/// conception, la racine n'étant d'aucun domaine (README, « Lisible sans
/// la clé »).
fn in_clear(raw: &[u8], rounds: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let holds = |needle: &[u8]| raw.windows(needle.len()).any(|w| w == needle);
    for round in rounds {
        for path in PATHS {
            let full = format!("{round}:{path}");
            if holds(&mark(&full)[..64]) {
                found.push(full);
            }
            let name = name_of(round, path);
            if holds(name.as_bytes()) {
                found.push(format!("nom {name}"));
            }
        }
    }
    found
}

/// Témoin : sur un volume en clair, le motif écrit est bien retrouvé
/// (la recherche n'est pas aveugle).
#[test]
#[cfg_attr(
    miri,
    ignore = "témoin de la recherche dans l'image brute, sans code unsafe propre : il ne fait que chercher trois motifs dans 8 Mio, que Miri passerait octet par octet"
)]
fn the_mark_is_found_in_a_clear_volume() {
    let (server, _) = boot(MemDevice::new(BLOCKS));
    assert_eq!(write_everywhere(&server, "clair").len(), PATHS.len());
    let raw = into_device(server).to_bytes();
    // Chaque motif et chaque nom.
    assert_eq!(in_clear(&raw, &["clair"]).len(), 2 * PATHS.len());
}

/// Les dossiers des clients faits hors d'un domaine chiffré (relevé sous
/// QEMU par l'assemblage sur la 0.21.3 : `home` et `prive/*` en clair).
fn clear_dirs<D: BlockDeviceMut>(w: &FsWriter<D>) -> Vec<&'static str> {
    ["home", "prive/bureau", "prive/reseau"]
        .into_iter()
        .filter(|path| {
            let mut b = ardoise_core::Budget::new(1 << 20);
            let Ok((id, _)) = w.resolve(path.as_bytes(), &mut b) else {
                return false;
            };
            let domain = w.stat(id, &mut b).unwrap().domain;
            w.domains()
                .get(domain as usize)
                .is_none_or(|d| d.cipher == 0)
        })
        .collect()
}

/// Les images qu'une coupure laisserait après chaque vidage du disque,
/// de la demande d'activation à la fin de la réadmission.
fn activation_flushes() -> Vec<MemDevice> {
    let flushes = Rc::new(RefCell::new(Vec::new()));
    let on = Rc::new(Cell::new(false));
    let dev = Recording {
        dev: served_clear(),
        flushes: Rc::clone(&flushes),
        on: Rc::clone(&on),
    };
    let (server, _) = boot_on(dev, true);
    on.set(true);
    client(&server, BUREAU).activate(PHRASE).unwrap();
    readmit(&server);
    on.set(false);
    drop(server);
    flushes.take()
}

/// Après une coupure à `image`, démarré avec ou sans aléa : écrit par
/// chaque chemin verrouillé, puis déverrouillé et réadmis ; rend les
/// motifs et noms en clair si le chiffrement est activé, et ce qui a été
/// servi. Les vidages de cette seconde réadmission (après déverrouillage)
/// sont gardés à leur tour, et chacun est coupé de même (relecture de la
/// 0.21.4, m5) quand `again`.
fn cut_then_write(
    image: MemDevice,
    entropy: bool,
    again: bool,
) -> (KeyState, Vec<String>, Vec<String>) {
    let flushes = Rc::new(RefCell::new(Vec::new()));
    let on = Rc::new(Cell::new(false));
    let dev = Recording {
        dev: image,
        flushes: Rc::clone(&flushes),
        on: Rc::clone(&on),
    };
    let (server, _) = boot_on(dev, entropy);
    let first = state(&server);
    let mut accepted = write_everywhere(&server, "verrouille");
    if first == KeyState::Locked {
        on.set(true);
        client(&server, BUREAU)
            .unlock(false, PHRASE)
            .unwrap_or_else(|e| panic!("déverrouillage refusé ({e:?}) avec aléa = {entropy}"));
        readmit(&server);
        on.set(false);
    }
    accepted.extend(write_everywhere(&server, "deverrouille"));
    let dirs = clear_dirs(server.borrow().volume().writer());
    let raw = into_device(server).dev.to_bytes();
    let mut found = Vec::new();
    if first != KeyState::Clear {
        found = in_clear(&raw, &["verrouille", "deverrouille"]);
        found.extend(dirs.iter().map(|d| format!("dossier {d}")));
    }
    if again {
        for (k, image) in flushes.take().into_iter().enumerate() {
            let (_, more, _) = cut_then_write(image, entropy, false);
            found.extend(
                more.into_iter()
                    .map(|f| format!("{f} (coupé après le vidage {k} de la seconde réadmission)")),
            );
        }
    }
    (first, found, accepted)
}

/// Constats 1 et 2 de la relecture de la 0.21.3 : une coupure après
/// chaque vidage de l'activation et de la réadmission, puis un démarrage
/// avec ou sans aléa ; sur un volume chiffré, aucun motif en clair.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn no_client_byte_is_ever_written_in_clear_whatever_the_cut() {
    let images = activation_flushes();
    // Douze vidages de l'activation (onze jusqu'à la 0.21.8 ; la 0.22.0
    // pose sa marque d'effacement au bloc 0 à la place du premier
    // superbloc effacé, et l'ôte, vidée, à la fin de la construction), un
    // de la réadmission (validation de l'admission). La 0.21.3 en avait
    // deux de plus : `home` fait et validé en clair par l'activation,
    // avant la réadmission (constat 2).
    assert_eq!(
        images.len(),
        13,
        "vidages de l'activation et de la réadmission"
    );
    let mut encrypted = 0;
    let mut leaks = Vec::new();
    for (i, image) in images.into_iter().enumerate() {
        for entropy in [true, false] {
            let (first, found, accepted) = cut_then_write(image.clone(), entropy, true);
            if !found.is_empty() {
                leaks.push(format!(
                    "vidage {i}, aléa = {entropy}, {first:?} : {found:?}"
                ));
            }
            if first != KeyState::Clear {
                encrypted += 1;
                if entropy {
                    // Déverrouillé avec aléa : tous les chemins servent.
                    assert_eq!(
                        accepted
                            .iter()
                            .filter(|a| a.starts_with("deverrouille"))
                            .count(),
                        PATHS.len(),
                        "coupure après le vidage {i} : {accepted:?}"
                    );
                }
            }
        }
    }
    assert!(leaks.is_empty(), "en clair :\n{}", leaks.join("\n"));
    assert!(
        encrypted > 0,
        "au moins une coupure laisse un volume chiffré"
    );
}

/// Une image `mkfs --chiffre` démarrée sans aléa (constat 1) : verrouillée
/// puis déverrouillée, aucun compte chiffré ne peut se faire ; aucun
/// client n'a de droit sur des données, rien n'est écrit en clair, et le
/// compte qui attend la clé se distingue de celui qui manque d'aléa.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_mkfs_encrypted_image_booted_without_entropy_gives_no_right_to_data() {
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
    let (server, _) = boot_on(w.into_device(), false);
    assert_eq!(state(&server), KeyState::Locked);
    let table = parse_table(TABLE).unwrap();
    let results = |server: &Shared| {
        server
            .borrow_mut()
            .account(&table, 1_000)
            .iter()
            .map(|a| a.result.as_ref().err().copied())
            .collect::<Vec<_>>()
    };
    assert_eq!(results(&server), [Some(Status::Locked); 2]);
    assert!(write_everywhere(&server, "verrouille").is_empty());
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    readmit(&server);
    assert_eq!(results(&server), [Some(Status::NoEntropy); 2]);
    assert!(write_everywhere(&server, "deverrouille").is_empty());
    refused(client(&server, RESEAU).open(b"x", NEW), Status::Denied);
    refused(client(&server, BUREAU).private(true), Status::Denied);
    // Rien de fait en clair : ni `home`, ni `prive` (relevé sous QEMU par
    // l'assemblage sur la 0.21.3 : faits en clair, Notes y écrivait).
    {
        let s = server.borrow();
        let w = s.volume().writer();
        let mut b = ardoise_core::Budget::new(1 << 20);
        assert!(w.resolve(b"home", &mut b).is_err(), "home fait en clair");
        assert!(w.resolve(b"prive", &mut b).is_err(), "prive fait en clair");
    }
    let raw = into_device(server).to_bytes();
    assert!(in_clear(&raw, &["verrouille", "deverrouille"]).is_empty());
}

/// La réadmission d'un essai : ce que la boucle d'`ardoised` appelle.
type Readmit<D> = Box<dyn Fn(&mut Server<ArdoiseVolume<D>>) -> Result<(), ReadmitError>>;

/// La boucle d'`ardoised` : la demande servie, puis la réadmission
/// qu'elle appelle (`readmit`), **avant** que la réponse parte.
struct Readmitting<D: BlockDeviceMut> {
    server: Shared<D>,
    caller: u64,
    readmit: Readmit<D>,
}

impl<D: BlockDeviceMut> Link for Readmitting<D> {
    type Error = ();

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), ()> {
        let mut s = self.server.borrow_mut();
        let (words, len) = s.serve(self.caller, words, data, 1_000, reply);
        let answered = s.readmitted(words, |s, _| (self.readmit)(s));
        Ok((answered, if answered == words { len } else { 0 }))
    }
}

/// Le client des clés, sa réadmission faite pour de bon (l'admission de
/// la table), puis échouée comme `fails` le dit (compte ou validation).
fn keys_client(
    server: &Shared,
    fails: &Rc<Cell<Option<ReadmitError>>>,
) -> Client<Readmitting<MemDevice>> {
    let fails = Rc::clone(fails);
    Client::new(Readmitting {
        server: Rc::clone(server),
        caller: BUREAU,
        readmit: Box::new(move |s| {
            admit_server(s);
            fails.get().map_or(Ok(()), Err)
        }),
    })
}

/// Un volume chiffré, refermé : démarré, verrouillé.
fn locked_volume() -> Shared {
    let (server, _) = boot(MemDevice::new(BLOCKS));
    client(&server, BUREAU).activate(PHRASE).unwrap();
    readmit(&server);
    serves(&server);
    boot(into_device(server)).0
}

/// Constat 3 : le déverrouillage n'est répondu qu'après la réadmission :
/// à sa réponse, les clients sont déjà admis (le bureau écrit sans
/// réadmission de l'essai) ; si un compte échoue, la réponse est cet échec
/// (le volume, ouvert par la bonne phrase, le reste).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_unlock_is_answered_only_once_the_clients_are_admitted_again() {
    let server = locked_volume();
    let fails = Rc::new(Cell::new(None));
    keys_client(&server, &fails).unlock(false, PHRASE).unwrap();
    assert_eq!(state(&server), KeyState::Unlocked);
    assert_eq!(server.borrow_mut().take_readmission(), None);
    serves(&server);
    let server = boot(into_device(server)).0;
    fails.set(Some(ReadmitError::Accounts(Status::NoEntropy)));
    assert_eq!(
        keys_client(&server, &fails).unlock(false, PHRASE).err(),
        Some(ardoise_proto::Error::Refused(Status::NoEntropy))
    );
    assert_eq!(state(&server), KeyState::Unlocked);
}

/// Relecture de la 0.21.4, m3 : une réadmission dont la validation échoue
/// ne laisse aucun droit sur des données, reverrouille le volume (l'état
/// des clés le dit), et un nouveau déverrouillage refait tout.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_readmission_that_cannot_commit_relocks_and_gives_no_right() {
    let server = locked_volume();
    let fails = Rc::new(Cell::new(Some(ReadmitError::Fatal(Status::Io))));
    assert_eq!(
        keys_client(&server, &fails).unlock(false, PHRASE).err(),
        Some(ardoise_proto::Error::Refused(Status::Io))
    );
    assert_eq!(state(&server), KeyState::Locked);
    refused(
        client(&server, BUREAU).stat_path(b"essai.txt"),
        Status::Denied,
    );
    refused(client(&server, BUREAU).private(true), Status::Denied);
    refused(
        client(&server, RESEAU).stat_path(b".reseau"),
        Status::Denied,
    );
    fails.set(None);
    keys_client(&server, &fails).unlock(false, PHRASE).unwrap();
    serves(&server);
}

/// Relecture de la 0.21.4, M1 : un volume chiffré dont `home` est en clair
/// avec des sous-dossiers (activé sur un arbre déjà là, comme `mkfs
/// --chiffre` sur un dossier, ou comme le laissait la 0.21.3 coupée) :
/// le compte refuse `home`, le bureau n'a aucun droit, rien de ce qu'il
/// tenterait n'est écrit, nom compris ; `reseau`, dans son dossier neuf,
/// est servi. Un tel volume est à reformater.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_encrypted_volume_with_a_clear_home_gives_no_right_to_it() {
    let mut dev = MemDevice::new(BLOCKS);
    let opts = BuildOptions {
        total_blocks: BLOCKS,
        uuid: [8; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut dev, &tree(&[("home/Documents/Photos/", b"")]), &opts).unwrap();
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(3))).unwrap();
    w.activate(PHRASE).unwrap();
    let (server, _) = boot(w.into_device());
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    readmit(&server);
    let table = parse_table(TABLE).unwrap();
    let results: Vec<_> = server
        .borrow_mut()
        .account(&table, 1_000)
        .iter()
        .map(|a| a.result.as_ref().err().copied())
        .collect();
    assert_eq!(results, [Some(Status::Corrupted), None]);
    refused(
        client(&server, BUREAU).open(b"Documents/nom-secret.txt", NEW),
        Status::Denied,
    );
    refused(client(&server, BUREAU).private(true), Status::Denied);
    assert_eq!(write_everywhere(&server, "ancien"), ["ancien:reseau/prive"]);
    // Le dossier privé vide du bureau, que le compte de `home` devait
    // ranger, est retiré ; `home`, plein, reste, sans droit.
    {
        let s = server.borrow();
        let mut b = ardoise_core::Budget::new(1 << 20);
        assert!(
            s.volume()
                .writer()
                .resolve(b"prive/bureau", &mut b)
                .is_err()
        );
    }
    let raw = into_device(server).to_bytes();
    assert!(!raw.windows(10).any(|w| w == b"nom-secret"));
    assert_eq!(in_clear(&raw, &["ancien"]), Vec::<String>::new());
}

/// Relecture de la 0.21.4, m1 : une validation au milieu de l'admission
/// (`PendingLimit`) rend durable un dossier privé vide, encore hors de son
/// domaine. Simulée par une validation entre l'admission et les comptes,
/// puis une coupure : au démarrage suivant, le dossier vide entre dans
/// son domaine chiffré, scellé (il n'y avait que son nom, déjà en clair
/// sous `prive`), et le service sert.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_empty_folder_committed_before_its_account_is_sealed_at_the_next_boot() {
    let server = locked_volume();
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    // Pas de réadmission : la table admise, validée, sans comptes.
    let _ = server.borrow_mut().take_readmission();
    {
        let mut s = server.borrow_mut();
        let table = parse_table(TABLE).unwrap();
        s.admit(&table[1], 1_000).unwrap();
        let w = s.volume().writer();
        let mut b = ardoise_core::Budget::new(1 << 20);
        assert!(w.resolve(b"prive/reseau", &mut b).is_ok());
        s.commit().unwrap();
    }
    let (server, _) = boot(into_device(server));
    unlock_and_serve(&server);
    assert!(clear_dirs(server.borrow().volume().writer()).is_empty());
}

/// Sans table des clients (`ARDOISE_CLIENTS` absent), `home` à tout
/// appelant : refusé sur un volume chiffré, où aucun compte ne le vérifie
/// (relecture de la 0.21.4, m2) ; donné sur un volume en clair.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn without_a_table_an_encrypted_volume_gives_home_to_nobody() {
    let (clear, _) = boot(MemDevice::new(BLOCKS));
    assert_eq!(clear.borrow_mut().grant_others(b"home", true), Ok(()));
    let server = locked_volume();
    assert_eq!(
        server.borrow_mut().grant_others(b"home", true),
        Err(GrantError::Root(Status::Denied))
    );
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    assert_eq!(
        server.borrow_mut().grant_others(b"home", true),
        Err(GrantError::Root(Status::Denied))
    );
}

/// Ce qui reste lisible sans la clé, vérifié plutôt que supposé (manuel) :
/// d'un fichier d'un dossier privé, ni son nom ni son contenu, mais sa
/// taille, ses dates, son parent (la forme de l'arbre) et son domaine ; la
/// table des domaines (usage et limites de chaque client).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn what_stays_readable_without_the_key() {
    let (server, _) = boot(MemDevice::new(BLOCKS));
    client(&server, BUREAU).activate(PHRASE).unwrap();
    readmit(&server);
    let mut reseau = client(&server, RESEAU);
    reseau.replace(b"cache", &[5; 5000]).unwrap();
    reseau.sync().unwrap();
    drop(reseau);
    let (file, dir) = {
        let s = server.borrow();
        let w = s.volume().writer();
        let mut b = ardoise_core::Budget::new(1 << 20);
        let file = w.resolve(b"prive/reseau/cache", &mut b).unwrap().0;
        (file, w.resolve(b"prive/reseau", &mut b).unwrap().0)
    };
    let (server, _) = boot(into_device(server));
    assert_eq!(state(&server), KeyState::Locked);
    let s = server.borrow();
    let w = s.volume().writer();
    let mut b = ardoise_core::Budget::new(1 << 20);
    assert!(w.resolve(b"prive/reseau/cache", &mut b).is_err(), "nom lu");
    let stat = w.stat(file, &mut b).unwrap();
    assert_eq!((stat.size, stat.parent), (5000, dir));
    assert!(stat.created.is_some() && stat.modified.is_some());
    let domain = &w.domains()[stat.domain as usize];
    assert!(domain.cipher != 0 && domain.usage > 0);
    assert!(w.stat(dir, &mut b).unwrap().size > 0, "taille du dossier");
    assert!(w.resolve(b"system/version", &mut b).is_ok());
    assert!(w.resolve(b"prive/reseau", &mut b).is_ok());
}

/// Relecture de la 0.21.4, m4 : un client qui perd son compte vérifié
/// (`withdraw` après un compte en échec, ou ici une réadmission qui ne
/// valide pas : le même `disown`) perd aussi ses poignées dérivées
/// (étiquettes rendues au noyau pour révocation) et ses ouvertures, dont
/// celles qui visent son dossier privé ; déverrouillé et réadmis, il
/// retrouve ses droits. Qu'un compte en échec retire le dossier privé
/// vide, l'essai du `home` en clair le montre.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_lost_account_takes_back_derived_handles_and_open_folders() {
    let server = locked_volume();
    let fails = Rc::new(Cell::new(None));
    keys_client(&server, &fails).unlock(false, PHRASE).unwrap();
    let tag = client(&server, BUREAU).private(true).unwrap();
    let mut own = client(&server, tag);
    let dir = own
        .open(b"", ardoise_proto::OpenFlags::DIRECTORY)
        .unwrap()
        .handle;
    let mut name = [0; ardoise_proto::NAME_MAX];
    assert_eq!(own.next_entry(dir, b"", &mut name).unwrap(), None);
    while server.borrow_mut().take_revoked().is_some() {}
    client(&server, BUREAU).lock().unwrap();
    fails.set(Some(ReadmitError::Fatal(Status::Io)));
    assert!(keys_client(&server, &fails).unlock(false, PHRASE).is_err());
    assert!(
        own.next_entry(dir, b"", &mut name).is_err(),
        "ouverture gardée"
    );
    refused(
        own.open(b"", ardoise_proto::OpenFlags::DIRECTORY),
        Status::Denied,
    );
    assert_eq!(server.borrow_mut().take_revoked(), Some(tag));
    fails.set(None);
    keys_client(&server, &fails).unlock(false, PHRASE).unwrap();
    let tag = client(&server, BUREAU).private(true).unwrap();
    assert!(
        client(&server, tag)
            .open(b"", ardoise_proto::OpenFlags::DIRECTORY)
            .is_ok()
    );
}

/// Une image `mkfs --chiffre` : chiffrée, sans aucun dossier de client.
fn fresh_encrypted() -> MemDevice {
    let mut dev = MemDevice::new(BLOCKS);
    let opts = BuildOptions {
        total_blocks: BLOCKS,
        uuid: [5; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(4))).unwrap();
    w.activate(PHRASE).unwrap();
    w.into_device()
}

/// Une réadmission qui échoue au milieu, avant toute validation : les
/// clients admis (dossiers créés), sans comptes ni validation.
fn half_admitted<D: BlockDeviceMut>(s: &mut Server<ArdoiseVolume<D>>, which: &[usize]) {
    let table = parse_table(TABLE).unwrap();
    s.allow_derive(0);
    for &k in which {
        s.admit(&table[k], 1_000).unwrap();
    }
    let _ = s.account(&table, 1_000);
}

/// Relecture du correctif, point 2 : une réadmission `Fatal` abandonne des
/// dossiers créés et non validés ; leurs identifiants, réattribués à la
/// réadmission suivante, ne doivent pas passer pour ceux d'un autre client
/// (`Taken`). Ici `reseau` d'abord, seul, puis tous dans l'ordre de la
/// table : chaque compte est appliqué.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn abandoned_folders_leave_no_stale_owner_behind() {
    let (server, _) = boot_on(fresh_encrypted(), true);
    let mut keys = Client::new(Readmitting {
        server: Rc::clone(&server),
        caller: BUREAU,
        readmit: Box::new(|s| {
            half_admitted(s, &[1]);
            Err(ReadmitError::Fatal(Status::Io))
        }),
    });
    assert!(keys.unlock(false, PHRASE).is_err());
    drop(keys);
    assert_eq!(state(&server), KeyState::Locked);
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    assert_eq!(
        server.borrow_mut().take_readmission(),
        Some(Readmission::Unlocked)
    );
    assert_eq!(admit(&server), 2, "chaque compte appliqué");
}

/// Un disque dont les `broken` prochaines lectures échouent.
struct Flaky {
    dev: MemDevice,
    broken: Rc<Cell<u32>>,
}

impl BlockDevice for Flaky {
    fn block_count(&self) -> u64 {
        self.dev.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        if self.broken.get() > 0 {
            self.broken.set(self.broken.get() - 1);
            return Err(IoError);
        }
        self.dev.read_block(index, buf)
    }
}

impl BlockDeviceMut for Flaky {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        self.dev.write_block(index, data)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.dev.flush()
    }
}

/// Relecture du correctif, point 1 : une réadmission `Fatal` dont le
/// reverrouillage échoue (disque illisible le temps de `give_up`) : l'échec
/// est rendu (`ardoised` le dit au journal), l'état des clés dit la vérité
/// (`Unlocked`), aucun client n'a de droit, et rien d'abandonné n'est
/// validé. L'abandon lui-même relit la table des domaines depuis le cache
/// et n'échoue pas ici ; s'il échouait, `give_up` ne verrouillerait pas,
/// verrouiller validant d'abord ce qui attend.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_relock_that_fails_is_said_and_gives_no_right() {
    let broken = Rc::new(Cell::new(0));
    let dev = Flaky {
        dev: fresh_encrypted(),
        broken: Rc::clone(&broken),
    };
    let (server, _) = boot_on(dev, true);
    let said = Rc::new(Cell::new(None));
    let mut keys = Client::new(Readmitting {
        server: Rc::clone(&server),
        caller: BUREAU,
        readmit: Box::new({
            let broken = Rc::clone(&broken);
            let said = Rc::clone(&said);
            move |s| {
                half_admitted(s, &[0, 1]);
                // Le disque devient illisible le temps de `give_up`.
                broken.set(u32::MAX);
                said.set(Some(s.give_up()));
                broken.set(0);
                Err(ReadmitError::Fatal(Status::Io))
            }
        }),
    });
    assert_eq!(
        keys.unlock(false, PHRASE).err(),
        Some(ardoise_proto::Error::Refused(Status::Io))
    );
    drop(keys);
    assert!(matches!(said.get(), Some(Err(_))), "{:?}", said.get());
    assert_eq!(state(&server), KeyState::Unlocked);
    refused(
        client(&server, BUREAU).stat_path(b"essai.txt"),
        Status::Denied,
    );
    refused(client(&server, BUREAU).private(true), Status::Denied);
    refused(
        client(&server, RESEAU).stat_path(b".reseau"),
        Status::Denied,
    );
    // Rien d'abandonné validé : les dossiers créés par la réadmission
    // échouée ne sont pas sur le disque.
    let (server, _) = boot_on(into_device(server).dev, true);
    let s = server.borrow();
    let mut b = ardoise_core::Budget::new(1 << 20);
    assert!(s.volume().writer().resolve(b"prive", &mut b).is_err());
}
