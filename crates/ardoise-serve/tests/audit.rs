//! Les constats de l'audit de sécurité du 2026-12-24 qui touchent le
//! service, chacun rejoué : séquences de demandes, ou images falsifiées
//! hors ligne (`forge`, partagé avec les essais du cœur).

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
#[path = "../../ardoise-core/tests/common/forge.rs"]
mod forge;

use std::cell::Cell;
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, BuildOptions, Filesystem, FsWriter, IoError, MemDevice,
    WriteOptions, build,
};
use ardoise_format::{Block, DirEntry, ObjectKind};
use ardoise_proto::{Client, Kind, Metadata, NAME_MAX, OpenFlags, RECOVERY_LEN, Status};
use ardoise_serve::{
    ArdoiseVolume, DERIVED, DERIVED_PER_ORIGIN, GRAVES_MAX, GRAVES_PER_ORIGIN, Quota, Server,
    Volume,
};
use common::*;
use forge::forge_entries;

/// Un disque qui compte ses lectures et, passé `limit`, les refuse : un
/// parcours sans fin devient une erreur d'entrée-sortie au lieu de bloquer
/// l'essai, et un parcours borné se mesure.
struct Limited {
    inner: MemDevice,
    reads: Rc<Cell<u64>>,
    limit: u64,
}

impl BlockDevice for Limited {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.reads.set(self.reads.get() + 1);
        if self.reads.get() > self.limit {
            return Err(IoError);
        }
        self.inner.read_block(index, buf)
    }
}

impl BlockDeviceMut for Limited {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        self.inner.write_block(index, data)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.inner.flush()
    }
}

/// Lectures permises à un parcours des essais : très au-dessus de ce que
/// demande un volume de quelques dizaines d'objets, très en dessous d'un
/// parcours exponentiel ou sans fin.
const READS: u64 = 20_000;

fn image(spec: &[(&str, &[u8])]) -> MemDevice {
    let mut device = MemDevice::new(1024);
    let options = BuildOptions {
        total_blocks: 1024,
        uuid: [7; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &tree(spec), &options).unwrap();
    device
}

fn id_of(device: &MemDevice, path: &[u8]) -> u64 {
    Filesystem::mount(device.clone())
        .unwrap()
        .resolve(path, &mut ardoise_core::Budget::new(4096))
        .unwrap()
        .0
}

fn limited(device: MemDevice) -> (ArdoiseVolume<Limited>, Rc<Cell<u64>>) {
    let reads = Rc::new(Cell::new(0));
    let device = Limited {
        inner: device,
        reads: reads.clone(),
        limit: READS,
    };
    let writer = FsWriter::mount(device, WriteOptions::default()).unwrap();
    reads.set(0);
    (ArdoiseVolume::new(writer), reads)
}

fn names_of(c: &mut Client<Loop<Limited>>, path: &[u8]) -> Result<Vec<String>, Status> {
    let refusal = |e| match e {
        ardoise_proto::Error::Refused(status) => status,
        other => panic!("{other:?}"),
    };
    let dir = c.open(path, OpenFlags::DIRECTORY).map_err(refusal)?.handle;
    let mut out = Vec::new();
    let mut name = [0; NAME_MAX];
    let mut after = Vec::new();
    while let Some(entry) = c.next_entry(dir, &after, &mut name).map_err(refusal)? {
        after = name[..entry.len].to_vec();
        out.push(String::from_utf8(after.clone()).unwrap());
    }
    Ok(out)
}

// ---------------------------------------------------------------- A2

/// A2 : `ardoised` relancé repartait de l'étiquette dérivée 1. Une poignée
/// dérivée par H avant la relance (le noyau la garde : même point de
/// réception) portait alors l'étiquette que le service neuf donne au
/// dossier d'un autre. Chaque processus du service dérive désormais à
/// partir de son époque : aucune étiquette d'avant ne désigne quoi que ce
/// soit après.
#[test]
fn a_tag_derived_before_a_restart_names_nothing_after_it() {
    // Premier processus : H (appelant 1, `home`) dérive tout ce qu'il peut.
    let first = world();
    first.borrow_mut().allow_derive(1_000);
    let mut h = client(&first, 1);
    let old: Vec<u64> = (0..DERIVED_PER_ORIGIN)
        .map(|_| h.derive(b"", false).unwrap())
        .collect();

    // Le service est relancé : processus neuf, même volume, époque
    // suivante (l'horloge monotone a avancé).
    let second = world();
    second.borrow_mut().allow_derive(2_000_000);
    // La victime (appelant 2, `autre`) dérive son dossier, en écriture.
    let mut victim = client(&second, 2);
    let hers = victim.derive(b"", true).unwrap();
    assert_ne!(hers & DERIVED, 0);
    assert!(
        !old.contains(&hers),
        "une étiquette d'avant la relance est redonnée"
    );
    // H rejoue ses vieilles poignées : aucune n'atteint rien.
    for tag in old {
        let mut stale = client(&second, tag);
        refused(stale.stat_path(b"secret.txt"), Status::Denied);
        refused(stale.open(b"secret.txt", RW), Status::Denied);
        refused(stale.derive(b"", false), Status::Denied);
        refused(stale.release(), Status::Denied);
    }
    // La victime tient toujours la sienne.
    let mut child = client(&second, hers);
    assert_eq!(content(&mut child, b"secret.txt"), b"secret");
}

/// A2, la décision du processus du service (relecture de la 0.21.7, m1 et
/// m3) : sans révocation des poignées d'avant, personne ne dérive ; une
/// horloge nulle (un noyau sans fréquence la rend telle à chaque processus)
/// ne fait pas une époque, l'aléa prend sa place ; sans l'un ni l'autre,
/// personne ne dérive.
#[test]
fn the_epoch_needs_the_revocation_and_a_clock_or_randomness_that_is_not_zero() {
    use ardoise_serve::derive_epoch;
    assert_eq!(derive_epoch(true, Some(7), Some(9)), Some(7));
    assert_eq!(derive_epoch(false, Some(7), Some(9)), None);
    assert_eq!(derive_epoch(true, Some(0), Some(9)), Some(9));
    assert_eq!(derive_epoch(true, None, Some(9)), Some(9));
    assert_eq!(derive_epoch(true, Some(0), Some(0)), None);
    assert_eq!(derive_epoch(true, None, None), None);
    // Seuls les 62 bits bas font le numéro : nuls, l'époque l'est aussi.
    assert_eq!(derive_epoch(true, Some(DERIVED), Some(3)), Some(3));
    assert_eq!(derive_epoch(true, Some(1 << 62), None), None);
}

/// Tant que le processus n'a pas d'époque, le service refuse de dériver ;
/// et une époque redonnée plus petite ne fait pas reculer les numéros.
#[test]
fn numbers_never_go_back_within_a_process() {
    let server = world();
    let mut one = client(&server, 1);
    refused(one.derive(b"", false), Status::Unsupported);
    server.borrow_mut().allow_derive(1_000);
    let first = one.derive(b"", false).unwrap();
    server.borrow_mut().allow_derive(5);
    let second = one.derive(b"", false).unwrap();
    assert!(second > first, "{second:#x} après {first:#x}");
}

// ---------------------------------------------------------------- A3

/// A3 : `home/.~sfs-1` est un reste de vidage dont une entrée le désigne
/// lui-même. Lister `home` (sans droit d'écriture) le vidait : la pile
/// grandissait d'une entrée par tour, sans fin. Le listage répond, le reste
/// falsifié est tu et laissé.
#[test]
fn listing_beside_a_directory_that_contains_itself_ends() {
    let mut device = image(&[("home/lisezmoi.txt", b"bonjour"), ("home/.~sfs-1/x/", b"")]);
    let grave = id_of(&device, b"home/.~sfs-1");
    forge_entries(&mut device, grave, |entries| entries[0].object = grave);

    let (volume, reads) = limited(device);
    let server = Rc::new(std::cell::RefCell::new(Server::new(volume)));
    server.borrow_mut().grant(3, b"home", false).unwrap();
    let mut reader = client(&server, 3);
    assert_eq!(names_of(&mut reader, b""), Ok(vec!["lisezmoi.txt".into()]));
    assert!(reads.get() < READS, "{} lectures", reads.get());
}

/// Un volume qui ment : son dossier tu ne se vide jamais (chaque fichier
/// retiré est encore là). Le service ne croit pas ses volumes sur parole —
/// celui d'ext4 lit un disque étranger.
struct Bottomless {
    /// Retraits demandés.
    removed: Rc<Cell<u64>>,
    /// Dossiers tus à la racine, numérotés à partir de 2.
    leftovers: u64,
    /// Ce qu'il annonce d'objets.
    objects: u64,
}

impl Bottomless {
    fn new(removed: &Rc<Cell<u64>>) -> Self {
        Self {
            removed: Rc::clone(removed),
            leftovers: 1,
            objects: 100,
        }
    }

    /// Le nom tu du dossier `id`.
    fn name(id: u64) -> Vec<u8> {
        format!(".~sfs-{id:016x}").into_bytes()
    }

    /// Les dossiers tus de la racine.
    fn hidden(&self) -> std::ops::Range<u64> {
        2..2 + self.leftovers
    }

    /// Le dossier tu que `name` nomme, sans rien chercher (sous Miri,
    /// fabriquer chaque nom pour le comparer coûterait des minutes).
    fn named(&self, name: &[u8]) -> Option<u64> {
        let digits = std::str::from_utf8(name.strip_prefix(b".~sfs-")?).ok()?;
        let id = u64::from_str_radix(digits, 16).ok()?;
        (digits.len() == 16 && self.hidden().contains(&id)).then_some(id)
    }
}

/// Le fichier que chaque dossier tu porte, et qui ne s'en va jamais.
const ENDLESS: u64 = 1 << 40;

impl Volume for Bottomless {
    fn root(&self) -> u64 {
        1
    }
    fn objects_bound(&self) -> u64 {
        self.objects
    }
    fn sweeps_replacements(&self) -> bool {
        true
    }
    fn lookup(&mut self, dir: u64, name: &[u8]) -> Result<(u64, Kind), Status> {
        if dir == 1 {
            return self
                .named(name)
                .map(|id| (id, Kind::Directory))
                .ok_or(Status::NotFound);
        }
        if self.hidden().contains(&dir) && name == b"f" {
            return Ok((ENDLESS, Kind::File));
        }
        Err(Status::NotFound)
    }
    fn stat(&mut self, id: u64) -> Result<Metadata, Status> {
        let kind = if id == ENDLESS {
            Kind::File
        } else {
            Kind::Directory
        };
        Ok(Metadata {
            kind,
            size: 0,
            modified: None,
            created: None,
        })
    }
    fn read(&mut self, _: u64, _: u64, _: &mut [u8]) -> Result<usize, Status> {
        Err(Status::Unsupported)
    }
    fn next(
        &mut self,
        dir: u64,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<(usize, u64)>, Status> {
        let (entry, id) = if dir == 1 {
            // Après un nom tu : le suivant ; sinon le premier qui suit.
            let next = match self.named(after) {
                Some(id) => Some(id + 1).filter(|id| self.hidden().contains(id)),
                None => self.hidden().find(|&id| Self::name(id).as_slice() > after),
            };
            let Some(id) = next else {
                return Ok(None);
            };
            (Self::name(id), id)
        } else if self.hidden().contains(&dir) {
            (b"f".to_vec(), ENDLESS)
        } else {
            return Ok(None);
        };
        name[..entry.len()].copy_from_slice(&entry);
        Ok(Some((entry.len(), id)))
    }
    fn create(&mut self, _: u64, _: &[u8], _: Kind, _: u64) -> Result<u64, Status> {
        // Comme un volume chiffré et verrouillé : aucun dossier n'est fait.
        Err(Status::Locked)
    }
    fn activate(&mut self, _: &[u8], _: u64) -> Result<[u8; RECOVERY_LEN], Status> {
        // « Reformaté » : et l'arbre d'avant y est toujours, sous les
        // mêmes numéros.
        Ok([7; RECOVERY_LEN])
    }
    fn write(&mut self, _: u64, _: u64, _: &[u8], _: u64) -> Result<(), Status> {
        Err(Status::Unsupported)
    }
    fn truncate(&mut self, _: u64, _: u64, _: u64) -> Result<(), Status> {
        Err(Status::Unsupported)
    }
    fn remove(&mut self, _: u64, _: &[u8], _: u64) -> Result<(), Status> {
        self.removed.set(self.removed.get() + 1);
        Ok(())
    }
    fn rename(&mut self, _: (u64, &[u8]), _: (u64, &[u8]), _: bool, _: u64) -> Result<(), Status> {
        Err(Status::Unsupported)
    }
    fn sync(&mut self) -> Result<u64, Status> {
        Ok(1)
    }
}

/// Un appelant, sans noyau entre lui et le service.
struct Direct(Rc<std::cell::RefCell<Server<Bottomless>>>, u64);

impl ardoise_proto::Link for Direct {
    type Error = ();

    fn call(
        &mut self,
        words: ardoise_proto::Words,
        data: &[u8],
        reply: &mut [u8; ardoise_proto::DATA_MAX],
    ) -> Result<(ardoise_proto::Words, usize), ()> {
        Ok(self.0.borrow_mut().serve(self.1, words, data, 1_000, reply))
    }
}

/// Un faux arbre, qui ne se vide jamais : chaque part du vidage y
/// « avance » sans que rien ne parte. C'est la borne des pas (quatre par
/// objet possible du volume) qui le fait sortir de la file : sans elle il
/// y resterait toujours, et chaque demande de chaque client paierait une
/// part pour lui (relecture de la 0.22.0 : aucun essai ne voyait cette
/// borne).
#[test]
fn a_tree_that_never_empties_leaves_the_queue() {
    let removed = Rc::new(Cell::new(0));
    let volume = Bottomless::new(&removed);
    let server = Rc::new(std::cell::RefCell::new(Server::new(volume)));
    server.borrow_mut().grant(1, b"", true).unwrap();
    let mut c = Client::new(Direct(Rc::clone(&server), 1));
    let dir = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let mut name = [0; NAME_MAX];
    // Le listage le tait et le retient ; la part de cette demande ne le
    // finit pas.
    assert_eq!(
        c.next_entry(dir, b"", &mut name).map(|e| e.is_some()),
        Ok(false)
    );
    assert_eq!(server.borrow().pending_trees(), 1);
    let steps = ardoise_serve::TREE_STEPS as u64;
    assert_eq!(removed.get(), steps);
    // Quatre pas par objet possible : 400, soit sept parts de 64 pas.
    let parts = 4 * 100 / steps + 1;
    for _ in 1..parts {
        assert_eq!(server.borrow().pending_trees(), 1);
        refused(c.stat_path(b"absent"), Status::NotFound);
    }
    assert_eq!(server.borrow().pending_trees(), 0);
    assert_eq!(removed.get(), parts * steps);
    // Plus aucune demande ne paie pour lui.
    refused(c.stat_path(b"absent"), Status::NotFound);
    assert_eq!(removed.get(), parts * steps);
}

/// La file des arbres à vider est bornée en tout ([`GRAVES_MAX`]), pas
/// seulement par appelant : les appelants passent (un verrouillage, un
/// abandon leur ôtent leurs droits, d'autres viennent), leurs arbres
/// restent. Sur ce volume qui ment, aucun ne finit jamais (relecture de
/// la 0.22.0 : aucun essai ne voyait cette borne).
#[test]
#[cfg_attr(
    miri,
    ignore = "quatre-vingts appelants et une file de 68 arbres servie à chaque demande : hors du plafond de Miri (joué en entier hors Miri)"
)]
fn the_queue_of_trees_is_bounded_whoever_comes_and_goes() {
    let removed = Rc::new(Cell::new(0));
    let leftovers = (GRAVES_MAX + 3 * GRAVES_PER_ORIGIN) as u64;
    let volume = Bottomless {
        leftovers,
        objects: u64::MAX / 8,
        ..Bottomless::new(&removed)
    };
    let server = Rc::new(std::cell::RefCell::new(Server::new(volume)));
    let mut name = [0; NAME_MAX];
    let mut most = 0;
    for round in 0..leftovers {
        let caller = 100 + round;
        server.borrow_mut().grant(caller, b"", true).unwrap();
        let mut c = Client::new(Direct(Rc::clone(&server), caller));
        let dir = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
        // Le listage tait ces dossiers et les retient ; qu'il aboutisse ou
        // qu'il soit refusé d'en avoir trop à taire n'y change rien.
        // Chacun reprend où le précédent s'est arrêté.
        let after = Bottomless::name(1 + round * GRAVES_PER_ORIGIN as u64);
        let _ = c.next_entry(dir, &after, &mut name);
        let pending = server.borrow().pending_trees();
        // Sa part au plus, et jamais plus que la file.
        assert!(
            (most..=(most + GRAVES_PER_ORIGIN).min(GRAVES_MAX)).contains(&pending),
            "appelant {caller} : {most} puis {pending}"
        );
        most = pending;
        // Il perd ses droits ; ses arbres restent à vider.
        let _ = server.borrow_mut().give_up();
        assert_eq!(server.borrow().pending_trees(), pending);
    }
    assert_eq!(most, GRAVES_MAX);
}

/// les arbres qu'il vidait : leurs numéros étaient ceux de l'ancien
/// volume. Sur ce volume qui ment, l'arbre d'avant est encore là sous les
/// mêmes numéros : sans l'oubli, le service continuerait d'y retirer des
/// fichiers (relecture de la 0.22.0 : aucun essai ne voyait cet oubli).
#[test]
fn a_reformat_forgets_the_trees_being_emptied() {
    let removed = Rc::new(Cell::new(0));
    let volume = Bottomless::new(&removed);
    let server = Rc::new(std::cell::RefCell::new(Server::new(volume)));
    let table = ardoise_serve::parse_table(b"9:bureau:partage+cles:1M/64").unwrap();
    {
        let mut s = server.borrow_mut();
        // Admis sans droit (le volume refuse de faire son dossier), mais
        // client des clés.
        s.admit(&table[0], 5).unwrap();
        s.grant(1, b"", true).unwrap();
    }
    let mut c = Client::new(Direct(Rc::clone(&server), 1));
    let dir = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let mut name = [0; NAME_MAX];
    assert_eq!(
        c.next_entry(dir, b"", &mut name).map(|e| e.is_some()),
        Ok(false)
    );
    assert_eq!(server.borrow().pending_trees(), 1);
    let mut keys = Client::new(Direct(Rc::clone(&server), 9));
    assert_eq!(
        keys.activate(b"phrase d'essai, publique"),
        Ok([7; RECOVERY_LEN])
    );
    assert_eq!(server.borrow().pending_trees(), 0);
    let before = removed.get();
    for _ in 0..3 {
        keys.key_state().unwrap();
    }
    assert_eq!(
        removed.get(),
        before,
        "le service vide encore l'arbre d'avant"
    );
}

/// Relecture de la 0.22.0, M2 : un arbre plus profond qu'une part, dont
/// le pied porte déjà — sur le disque — les noms tus sous lesquels ses
/// sous-dossiers profonds seraient remontés. Le vidage prend le nom tu
/// suivant, et l'arbre rend toute sa place ; avant, le renommage échouait,
/// l'arbre sortait de la file et gardait son quota pour toujours.
#[test]
#[cfg_attr(
    miri,
    ignore = "quarante niveaux et cent vingt dossiers à vider : hors du plafond de Miri (joué en entier hors Miri)"
)]
fn a_deep_tree_is_emptied_even_when_its_hidden_names_are_taken() {
    const DEPTH: usize = 40;
    let deep = format!("home/p/!/{}", "d/".repeat(DEPTH));
    let file = format!("{deep}f");
    let device = image(&[
        (file.as_str(), &[1; 5000]),
        ("home/lisezmoi.txt", b"bonjour"),
    ]);
    let mut w = FsWriter::mount(device, WriteOptions::default()).unwrap();
    let budget = &mut ardoise_core::Budget::new(1 << 20);
    // Le pied de l'arbre : c'est là que les sous-dossiers profonds sont
    // remontés. La chaîne passe par `!`, qui se range avant les noms tus :
    // elle est descendue avant que le vidage ne retire les pièges.
    let foot = w.resolve(b"home/p", budget).unwrap().0;
    let home = w.resolve(b"home", budget).unwrap().0;
    // Le nom tu de l'arbre lui-même, pris d'avance dans son parent.
    w.create(
        home,
        format!(".~sfs-{foot:016x}").as_bytes(),
        ObjectKind::Directory,
        budget,
    )
    .unwrap();
    // Le nom tu de chaque dossier de la chaîne, et les deux suivants, pris
    // d'avance au pied de l'arbre.
    let mut path = String::from("home/p/!");
    let mut traps = 1;
    for _ in 0..DEPTH {
        path.push_str("/d");
        let id = w.resolve(path.as_bytes(), budget).unwrap().0;
        for name in [
            format!(".~sfs-{id:016x}"),
            format!(".~sfs-{id:016x}-01"),
            format!(".~sfs-{id:016x}-02"),
        ] {
            w.create(foot, name.as_bytes(), ObjectKind::Directory, budget)
                .unwrap();
            traps += 1;
        }
    }
    w.sync().unwrap();
    let server = Rc::new(std::cell::RefCell::new(Server::new(ArdoiseVolume::new(w))));
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    let before = c.space().unwrap();
    c.remove_tree(b"p").unwrap();
    // Le pied, la chaîne, le fichier et les pièges : au plus quatre pas
    // par objet, 64 pas par demande.
    let objects = 3 + DEPTH as u64 + traps;
    for _ in 0..=4 * objects / ardoise_serve::TREE_STEPS as u64 {
        c.sync().unwrap();
    }
    assert_eq!(server.borrow().pending_trees(), 0);
    // Le piège posé dans `home` est un reste comme un autre : le listage
    // de `home` le retrouve, et il est vidé à son tour.
    assert_eq!(names(&mut c, b""), ["lisezmoi.txt"]);
    c.sync().unwrap();
    assert_eq!(server.borrow().pending_trees(), 0);
    let after = c.space().unwrap();
    // Toute la place comptée est revenue : celle d'un volume qui n'a
    // jamais porté l'arbre (la table des objets, elle, a grandi de
    // quelques blocs avec les numéros donnés).
    let clean = image(&[("home/lisezmoi.txt", b"bonjour")]);
    let clean = FsWriter::mount(clean, WriteOptions::default()).unwrap();
    let clean = Rc::new(std::cell::RefCell::new(Server::new(ArdoiseVolume::new(
        clean,
    ))));
    clean.borrow_mut().grant(1, b"home", true).unwrap();
    let clean = client(&clean, 1).space().unwrap();
    assert!(before.free + 5000 < clean.free, "{before:?}");
    assert!(
        after.used == clean.used && clean.free - after.free <= 8 * 4096,
        "{objects} objets à rendre : {before:?} → {after:?}, volume propre {clean:?}"
    );
    assert_eq!(names(&mut c, b""), ["lisezmoi.txt"]);
}

/// A3 : au démarrage, sans aucun client, le compte de `home` reprenait un
/// arbre où un dossier se contient : `adopt_tree` le réempilait sans fin,
/// et le superviseur relançait un service qui rebouclait.
#[test]
fn accounting_a_tree_where_a_directory_contains_itself_ends() {
    let mut device = image(&[("home/c/x/", b""), ("home/f", b"f")]);
    let c = id_of(&device, b"home/c");
    forge_entries(&mut device, c, |entries| entries[0].object = c);
    let home = id_of(&device, b"home");

    let (mut volume, reads) = limited(device);
    let quota = Quota {
        bytes: 1 << 20,
        objects: 100,
    };
    assert_eq!(
        volume
            .account(b"home", &[(home, b"home")], quota, false, &[], 5)
            .map(|_| ()),
        Err(Status::Corrupted)
    );
    assert!(reads.get() < READS, "{} lectures", reads.get());
}

/// A3 : un sous-dossier désigné par deux noms du même dossier, sur douze
/// niveaux, fait 4 096 chemins vers le fond ; chaque niveau de plus double
/// le travail de la reprise. Un objet n'a qu'un nom : la reprise compte ses
/// pas et s'arrête dès qu'elle en a fait plus qu'il n'y a d'objets.
#[test]
fn accounting_a_tree_with_twice_named_directories_is_bounded() {
    const DEPTH: usize = 12;
    let deep = format!("home/{}", "a/".repeat(DEPTH + 1));
    let mut device = image(&[(deep.as_str(), b"")]);
    let mut path = String::from("home");
    for _ in 0..DEPTH {
        path.push_str("/a");
        let dir = id_of(&device, path.as_bytes());
        forge_entries(&mut device, dir, |entries| {
            let twin = DirEntry {
                name: b"b".to_vec(),
                object: entries[0].object,
                kind: ObjectKind::Directory,
            };
            entries.push(twin);
        });
    }
    let home = id_of(&device, b"home");

    let (mut volume, reads) = limited(device);
    let quota = Quota {
        bytes: 1 << 20,
        objects: 100,
    };
    assert_eq!(
        volume
            .account(b"home", &[(home, b"home")], quota, false, &[], 5)
            .map(|_| ()),
        Err(Status::Corrupted)
    );
    assert!(reads.get() < READS, "{} lectures", reads.get());
    // Refusé au premier dossier nommé deux fois, pas à la borne (relecture
    // de la 0.21.7, m7) : quelques lectures, quelle que soit la taille du
    // volume.
    assert!(reads.get() < 64, "{} lectures", reads.get());
}

/// Troisième relecture de la 0.21.8, m8 : la mémoire de la reprise est
/// bornée. La borne abaissée à deux dossiers, un arbre sain de vingt
/// dossiers est repris en entier, et l'image aux dossiers nommés deux fois
/// reste refusée, par la borne des pas cette fois, sans épuiser les
/// lectures.
#[test]
#[cfg_attr(
    miri,
    ignore = "des milliers de pas jusqu'à la borne : 236 s mesurées sous Miri, trop près du plafond"
)]
fn the_memory_of_an_adoption_is_bounded_and_the_step_bound_still_holds() {
    let quota = Quota {
        bytes: 1 << 20,
        objects: 100,
    };
    // Sain, plus large que la mémoire : repris.
    let wide: Vec<String> = (0..20).map(|i| format!("home/d{i}/f")).collect();
    let spec: Vec<(&str, &[u8])> = wide.iter().map(|p| (p.as_str(), &b"x"[..])).collect();
    let device = image(&spec);
    let home = id_of(&device, b"home");
    let (volume, _) = limited(device);
    let mut volume = volume.remembering(2);
    let account = volume
        .account(b"home", &[(home, b"home")], quota, false, &[], 5)
        .unwrap();
    assert_eq!(account.objects, 41);

    // Forgé, au-delà de la mémoire : le jumeau du douzième niveau n'est
    // plus reconnu à vue, la borne des pas refuse.
    const DEPTH: usize = 12;
    let deep = format!("home/{}", "a/".repeat(DEPTH + 1));
    let mut device = image(&[(deep.as_str(), b"")]);
    let mut path = String::from("home");
    for _ in 0..DEPTH {
        path.push_str("/a");
        let dir = id_of(&device, path.as_bytes());
        forge_entries(&mut device, dir, |entries| {
            let twin = DirEntry {
                name: b"b".to_vec(),
                object: entries[0].object,
                kind: ObjectKind::Directory,
            };
            entries.push(twin);
        });
    }
    let home = id_of(&device, b"home");
    let (volume, reads) = limited(device);
    let mut volume = volume.remembering(0);
    assert_eq!(
        volume
            .account(b"home", &[(home, b"home")], quota, false, &[], 5)
            .map(|_| ()),
        Err(Status::Corrupted)
    );
    assert!(reads.get() < READS, "{} lectures", reads.get());
}

// ---------------------------------------------------------------- A4

/// A4 : une application dérive sept poignées, ouvre un fichier par chacune
/// et par la sienne, et ne ferme rien : elle tenait les huit sessions du
/// service, et tout autre client recevait `TooManyHandles` à chaque
/// ouverture. Chaque appelant admis et chaque poignée dérivée vivante a
/// maintenant sa session : personne n'occupe celle d'un autre.
#[test]
fn one_application_cannot_take_the_sessions_of_the_others() {
    let server = world();
    server.borrow_mut().allow_derive(0);
    let mut hog = client(&server, 1);
    let mut kept = Vec::new();
    hog.open(b"lisezmoi.txt", OpenFlags::READ).unwrap();
    for _ in 0..DERIVED_PER_ORIGIN {
        let tag = hog.derive(b"", false).unwrap();
        let mut c = client(&server, tag);
        c.open(b"lisezmoi.txt", OpenFlags::READ).unwrap();
        kept.push(c);
    }
    // Un autre client admis ouvre, ferme tout, et retrouve sa session.
    let mut other = client(&server, 2);
    for _ in 0..3 {
        let h = other.open(b"secret.txt", OpenFlags::READ).unwrap().handle;
        other.close(h).unwrap();
    }
    // Et un troisième, en lecture seule sur `home`.
    let mut third = client(&server, 3);
    third.open(b"lisezmoi.txt", OpenFlags::READ).unwrap();
    // Une poignée dérivée par l'autre aussi.
    let tag = other.derive(b"", false).unwrap();
    let mut child = client(&server, tag);
    child.open(b"secret.txt", OpenFlags::READ).unwrap();
}
