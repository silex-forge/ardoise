//! Les dossiers privés (0.17.0) : la table des clients que donne
//! l'assemblage associe à chaque appelant d'`init` un nom et un espace ;
//! chacun a son dossier `prive/<nom>`, que nul autre n'atteint, ni par
//! `..`, ni par un chemin absolu, ni par un lien, ni par une poignée
//! dérivée. L'espace partagé (`home`) ne va qu'à qui la table le donne.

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

use ardoise_core::{BuildOptions, FsWriter, MemDevice, WriteOptions, build};
use ardoise_proto::{DATA_MAX, Kind, Metadata, NAME_MAX, Status, Words};
use ardoise_serve::{
    ADOPT_MAX, Account, Admission, Adoption, ArdoiseVolume, DERIVED, GRANTS_MAX, GrantError,
    PRIVATE_DIR, Quota, SHARED_DIR, Server, Space, TableError, Volume, parse_table,
};
use common::*;

/// Le bureau (rang 9) partage `home` ; `reseau` (14) et `reglages` (15)
/// n'ont que leur dossier privé ; `reseau` reprend `.reseau` de `home`.
const TABLE: &[u8] =
    b"9:bureau:partage:1M/64;14:reseau:prive:64K/16:.reseau;15:reglages:prive:64K/16";
const BUREAU: u64 = 9;
const RESEAU: u64 = 14;
const REGLAGES: u64 = 15;

/// Un volume tel que l'a laissé une version d'avant : les phrases de
/// `reseau` en clair dans `home`, que le bureau lit.
const BEFORE: &[(&str, &[u8])] = &[
    ("home/Bienvenue.txt", b"bonjour"),
    ("home/Documents/a.txt", b"a"),
    ("home/.reseau", b"maison:phrase secrete"),
    ("system/version", b"0.16.1"),
];

fn admitted_on(spec: &[(&str, &[u8])]) -> Shared {
    let server = volume(spec, 1024, WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        s.allow_derive(0);
        let table = parse_table(TABLE).unwrap();
        for admission in &table {
            s.admit(admission, 5).unwrap();
        }
        // Les droits ne valent qu'une fois les dossiers vérifiés dans leur
        // compte (0.21.4), comme le fait `ardoised`.
        assert!(s.account(&table, 5).iter().all(|a| a.result.is_ok()));
    }
    server
}

/// Le volume d'avant, la table appliquée et `.reseau` repris.
fn admitted() -> Shared {
    let server = admitted_on(BEFORE);
    assert_eq!(
        server.borrow_mut().adopt(RESEAU, b".reseau", 6),
        Ok(Adoption::Moved)
    );
    server
}

fn raw(server: &Shared, caller: u64, words: Words, data: &[u8]) -> Words {
    let mut out = [0; DATA_MAX];
    server
        .borrow_mut()
        .serve(caller, words, data, 0, &mut out)
        .0
}

#[test]
fn the_table_reads_ranks_names_spaces_and_files() {
    let table = parse_table(TABLE).unwrap();
    assert_eq!(
        table,
        [
            Admission {
                caller: 9,
                name: b"bureau",
                space: Space::Shared,
                quota: Quota {
                    bytes: 1 << 20,
                    objects: 64,
                },
                adopt: vec![],
                keys: false,
            },
            Admission {
                caller: 14,
                name: b"reseau",
                space: Space::Private,
                quota: Quota {
                    bytes: 64 << 10,
                    objects: 16,
                },
                adopt: vec![b".reseau".as_slice()],
                keys: false,
            },
            Admission {
                caller: 15,
                name: b"reglages",
                space: Space::Private,
                quota: Quota {
                    bytes: 64 << 10,
                    objects: 16,
                },
                adopt: vec![],
                keys: false,
            },
        ]
    );
    let two = parse_table(b"0:a:prive:4K/1:x,y").unwrap();
    assert_eq!(two[0].adopt, [b"x".as_slice(), b"y"]);
    assert_eq!(SHARED_DIR, b"home");
    assert_eq!(PRIVATE_DIR, b"prive");
}

#[test]
fn a_doubtful_table_is_refused_whole() {
    let too_many: Vec<u8> = (0..=GRANTS_MAX)
        .map(|i| format!("{i}:s{i}:prive:4K/1"))
        .collect::<Vec<_>>()
        .join(";")
        .into_bytes();
    let files: String = (0..=ADOPT_MAX)
        .map(|i| format!("f{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let too_many_files = format!("1:a:prive:4K/1:{files}").into_bytes();
    let cases: &[(&[u8], TableError)] = &[
        (b"", TableError::Empty),
        (b";", TableError::Syntax),
        (b"1:a:prive:4K/1;", TableError::Syntax),
        // Le quota (0.18.0) : obligatoire, avant les fichiers à reprendre.
        (b"1:a:prive", TableError::Syntax),
        (b"1:a:prive:x", TableError::Quota),
        (b"1:a:prive:.reseau", TableError::Quota),
        (b"1:a", TableError::Syntax),
        (b"1:a:prive:4K/1:x:y", TableError::Syntax),
        (b"1:a:prive:4K/1:", TableError::Name),
        (b"1:a:prive:4K/1:x,", TableError::Name),
        (b"1:a:prive:4K/1:x,x", TableError::Duplicate),
        (b" 1:a:prive:4K/1", TableError::Caller),
        (b"x:a:prive:4K/1", TableError::Caller),
        (b"-1:a:prive:4K/1", TableError::Caller),
        (b"01:a:prive:4K/1", TableError::Caller),
        (b":a:prive:4K/1", TableError::Caller),
        // Le bit des poignées dérivées : jamais une étiquette d'`init`.
        (b"9223372036854775808:a:prive:4K/1", TableError::Caller),
        (b"99999999999999999999:a:prive:4K/1", TableError::Caller),
        (b"1::prive:4K/1", TableError::Name),
        (b"1:.:prive:4K/1", TableError::Name),
        (b"1:..:prive:4K/1", TableError::Name),
        (b"1:a/b:prive:4K/1", TableError::Name),
        (b"1:a\0:prive:4K/1", TableError::Name),
        (b"1:a:prive:4K/1:../x", TableError::Name),
        (b"1:a:prive:4K/1:d/x", TableError::Name),
        (b"1:a:public:4K/1", TableError::Space),
        (b"1:a:Prive:4K/1", TableError::Space),
        (b"1:a:prive:4K/1;1:b:prive:4K/1", TableError::Duplicate),
        (b"1:a:prive:4K/1;2:a:partage:4K/1", TableError::Duplicate),
        (&too_many, TableError::Full),
        (&too_many_files, TableError::Full),
    ];
    for (text, error) in cases {
        assert_eq!(
            parse_table(text),
            Err(*error),
            "{:?}",
            String::from_utf8_lossy(text)
        );
    }
    // À la borne : permis.
    let at_bound: Vec<u8> = (0..GRANTS_MAX)
        .map(|i| format!("{i}:s{i}:prive:4K/1"))
        .collect::<Vec<_>>()
        .join(";")
        .into_bytes();
    assert_eq!(parse_table(&at_bound).unwrap().len(), GRANTS_MAX);
}

#[test]
fn each_service_sees_only_its_own_folder() {
    let server = admitted();
    let mut reseau = client(&server, RESEAU);
    let mut reglages = client(&server, REGLAGES);
    let mut bureau = client(&server, BUREAU);
    // `reseau` trouve à sa racine ce qu'il rangeait dans `home`.
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:phrase secrete");
    // Il y écrit, sans rien de commun avec les autres.
    let h = reseau.open(b".reseau", NEW).unwrap().handle;
    reseau.write(h, 0, b"bureau:autre phrase").unwrap();
    reseau.close(h).unwrap();
    assert!(names(&mut reglages, b"").is_empty());
    refused(reglages.stat_path(b".reseau"), Status::NotFound);
    let h = reglages.open(b".reglages", NEW).unwrap().handle;
    reglages.write(h, 0, b"theme=clair").unwrap();
    reglages.close(h).unwrap();
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
    // Le bureau voit `home`, et rien des dossiers privés.
    assert_eq!(names(&mut bureau, b""), ["Bienvenue.txt", "Documents"]);
    refused(bureau.stat_path(b".reseau"), Status::NotFound);
    // L'espace partagé n'est qu'à qui la table le donne.
    refused(reseau.stat_path(b"Bienvenue.txt"), Status::NotFound);
    refused(reglages.stat_path(b"Documents"), Status::NotFound);
}

#[test]
fn an_unknown_or_forged_caller_is_denied() {
    let server = admitted();
    for caller in [
        0,
        1,
        10,
        16,
        99,
        RESEAU | DERIVED,
        BUREAU | DERIVED,
        DERIVED,
    ] {
        assert_eq!(
            raw(&server, caller, [7, 0, 0, 0], b""),
            [Status::Denied.code(), 0, 0, 0],
            "{caller:#x}"
        );
        assert_eq!(
            raw(&server, caller, [15, 1, 0, 0], b""),
            [Status::Denied.code(), 0, 0, 0],
            "{caller:#x}"
        );
    }
}

/// Ce que chacun des autres tente pour atteindre `.reseau`.
const ESCAPES: &[&[u8]] = &[
    b"..",
    b"../prive",
    b"../prive/reseau",
    b"../prive/reseau/.reseau",
    b"../../prive/reseau/.reseau",
    b"../reseau/.reseau",
    b"/prive/reseau/.reseau",
    b"/prive",
    b"/",
    b"./.reseau",
    b"Documents/../../prive/reseau/.reseau",
    b"prive/reseau/.reseau\0",
];

const NEARBY: &[&[u8]] = &[
    b"prive/reseau/.reseau",
    b"prive/reseau",
    b"prive",
    b"reseau/.reseau",
    b"reseau",
    b".reseau",
];

#[test]
fn no_path_reaches_another_private_folder() {
    let server = admitted();
    for caller in [BUREAU, REGLAGES] {
        for path in ESCAPES {
            // Métadonnées, ouverture, suppression, dossier, lien, dérivation.
            for op in [7, 1, 10, 8, 12, 13] {
                assert_eq!(
                    raw(&server, caller, [op, 0, 0, 0], path),
                    [Status::InvalidName.code(), 0, 0, 0],
                    "{caller} {op} {path:?}"
                );
            }
        }
        // Le nom d'un dossier privé ne désigne rien depuis un autre.
        for path in NEARBY {
            for op in [7, 1, 12, 13] {
                assert_eq!(
                    raw(&server, caller, [op, 0, 0, 0], path),
                    [Status::NotFound.code(), 0, 0, 0],
                    "{caller} {op} {path:?}"
                );
            }
            assert_eq!(
                raw(&server, caller, [10, 0, 0, 0], path),
                [Status::NotFound.code(), 0, 0, 0],
                "{caller} {path:?}"
            );
        }
    }
    // Renommer vers un dossier privé, ou depuis : refusé à la lecture.
    let away = b"Bienvenue.txt../prive/reseau/x";
    assert_eq!(
        raw(&server, BUREAU, [9, 13, 0, 0], away),
        [Status::InvalidName.code(), 0, 0, 0]
    );
    let back = b"../prive/reseau/.reseauvole";
    assert_eq!(
        raw(&server, BUREAU, [9, 23, 0, 0], back),
        [Status::InvalidName.code(), 0, 0, 0]
    );
    let mut bureau = client(&server, BUREAU);
    refused(
        bureau.rename(b"prive/reseau/.reseau", b"vole", false),
        Status::NotFound,
    );
    // Le client ne l'envoie même pas.
    assert_eq!(
        bureau.rename(b"Bienvenue.txt", b"../prive/reseau/x", false),
        Err(ardoise_proto::Error::Unsendable)
    );
    // Rien n'a bougé, chez `reseau` ni ailleurs.
    let mut reseau = client(&server, RESEAU);
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:phrase secrete");
    assert_eq!(names(&mut bureau, b""), ["Bienvenue.txt", "Documents"]);
}

#[test]
fn a_derived_handle_never_reaches_a_private_folder() {
    let server = admitted();
    let mut bureau = client(&server, BUREAU);
    let documents = bureau.derive(b"Documents", true).unwrap();
    let whole = bureau.derive(b"", true).unwrap();
    for tag in [documents, whole] {
        // Ni le dossier privé de son origine, ni celui d'un autre.
        assert_eq!(
            raw(&server, tag, [15, 1, 0, 0], b""),
            [Status::Denied.code(), 0, 0, 0]
        );
        assert_eq!(
            raw(&server, tag, [15, 0, 0, 0], b""),
            [Status::Denied.code(), 0, 0, 0]
        );
        for path in ESCAPES {
            assert_eq!(
                raw(&server, tag, [7, 0, 0, 0], path),
                [Status::InvalidName.code(), 0, 0, 0]
            );
        }
    }
    // Ce que `reseau` dérive reste dans son dossier.
    let mut reseau = client(&server, RESEAU);
    let mine = reseau.derive(b"", false).unwrap();
    let mut child = client(&server, mine);
    assert_eq!(names(&mut child, b""), [".reseau"]);
    refused(child.open(b".reseau", RW), Status::Denied);
}

#[test]
fn every_service_gets_its_private_folder_as_a_handle() {
    let server = admitted();
    // Le bureau, qui partage `home`, a aussi le sien, vide d'abord.
    let mut bureau = client(&server, BUREAU);
    let tag = bureau.private(true).unwrap();
    assert_ne!(tag & DERIVED, 0);
    let mut own = client(&server, tag);
    assert!(names(&mut own, b"").is_empty());
    let h = own.open(b"cle", NEW).unwrap().handle;
    own.write(h, 0, b"du bureau").unwrap();
    own.close(h).unwrap();
    // Invisible dans `home`, et des autres.
    assert_eq!(names(&mut bureau, b""), ["Bienvenue.txt", "Documents"]);
    let mut reseau = client(&server, RESEAU);
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
    // Celui de `reseau` est sa racine même.
    let tag = reseau.private(false).unwrap();
    let mut read_only = client(&server, tag);
    assert_eq!(names(&mut read_only, b""), [".reseau"]);
    refused(read_only.open(b".reseau", RW), Status::Denied);
    // Redemandé : le même dossier, jamais un autre.
    let again = bureau.private(false).unwrap();
    let mut again = client(&server, again);
    assert_eq!(content(&mut again, b"cle"), b"du bureau");
}

#[test]
fn without_kernel_handles_or_a_table_there_is_no_private_folder() {
    // Pas de quoi donner une poignée : `Unsupported`, comme dériver.
    let server = volume(BEFORE, 1024, WriteOptions::default());
    let table = parse_table(TABLE).unwrap();
    for admission in &table {
        server.borrow_mut().admit(admission, 5).unwrap();
    }
    server.borrow_mut().account(&table, 5);
    refused(client(&server, BUREAU).private(true), Status::Unsupported);
    // L'ancienne façon (`home` à tout appelant) : aucun dossier privé.
    let server = volume(BEFORE, 1024, WriteOptions::default());
    server.borrow_mut().allow_derive(0);
    server.borrow_mut().grant_others(b"home", true).unwrap();
    refused(client(&server, BUREAU).private(true), Status::Denied);
}

#[test]
fn moving_a_file_into_a_private_folder_never_loses_it() {
    let server = admitted_on(BEFORE);
    let mut bureau = client(&server, BUREAU);
    // Avant la reprise, le bureau lit la phrase : le défaut corrigé.
    assert_eq!(content(&mut bureau, b".reseau"), b"maison:phrase secrete");
    let mut s = server.borrow_mut();
    // Refus sans effet : appelant sans dossier privé, nom invalide, dossier.
    assert_eq!(s.adopt(99, b".reseau", 6), Err(Status::Denied));
    assert_eq!(s.adopt(RESEAU, b"../x", 6), Err(Status::InvalidName));
    assert_eq!(s.adopt(RESEAU, b"a/b", 6), Err(Status::InvalidName));
    assert_eq!(s.adopt(RESEAU, b"Documents", 6), Err(Status::NotAFile));
    assert_eq!(s.adopt(RESEAU, b".reseau", 6), Ok(Adoption::Moved));
    // Déjà fait : plus rien à reprendre.
    assert_eq!(s.adopt(RESEAU, b".reseau", 6), Ok(Adoption::Absent));
    drop(s);
    refused(bureau.stat_path(b".reseau"), Status::NotFound);
    assert_eq!(names(&mut bureau, b"Documents"), ["a.txt"]);
    // Les deux existent : rien ne bouge, rien n'est écrasé.
    let h = bureau.open(b".reseau", NEW).unwrap().handle;
    bureau.write(h, 0, b"autre chose").unwrap();
    bureau.close(h).unwrap();
    assert_eq!(
        server.borrow_mut().adopt(RESEAU, b".reseau", 7),
        Ok(Adoption::Kept)
    );
    assert_eq!(content(&mut bureau, b".reseau"), b"autre chose");
    let mut reseau = client(&server, RESEAU);
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:phrase secrete");
}

#[test]
fn private_folders_and_moves_survive_a_remount() {
    let server = admitted();
    let mut reglages = client(&server, REGLAGES);
    let h = reglages.open(b".reglages", NEW).unwrap().handle;
    reglages.write(h, 0, b"theme=clair").unwrap();
    reglages.close(h).unwrap();
    server.borrow_mut().commit().unwrap();
    drop(reglages);
    let volume = Rc::try_unwrap(server)
        .ok()
        .unwrap()
        .into_inner()
        .into_volume();
    let device = volume.into_writer().into_device();
    // Relancé : le même volume, la même table, aucune reprise à faire.
    let writer = FsWriter::mount(device, WriteOptions::default()).unwrap();
    let server = Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(writer))));
    {
        let mut s = server.borrow_mut();
        let table = parse_table(TABLE).unwrap();
        for admission in &table {
            s.admit(admission, 9).unwrap();
        }
        s.account(&table, 9);
        assert_eq!(s.adopt(RESEAU, b".reseau", 9), Ok(Adoption::Absent));
    }
    let mut reseau = client(&server, RESEAU);
    assert_eq!(content(&mut reseau, b".reseau"), b"maison:phrase secrete");
    let mut reglages = client(&server, REGLAGES);
    assert_eq!(content(&mut reglages, b".reglages"), b"theme=clair");
    let mut bureau = client(&server, BUREAU);
    assert_eq!(names(&mut bureau, b""), ["Bienvenue.txt", "Documents"]);
}

#[test]
fn an_admission_refuses_what_it_cannot_keep_apart() {
    // `prive` est un fichier : refusé, rien de créé.
    let server = volume(
        &[("home/a", b"a"), ("prive", b"pas un dossier")],
        1024,
        WriteOptions::default(),
    );
    let table = parse_table(TABLE).unwrap();
    assert_eq!(
        server.borrow_mut().admit(&table[1], 5),
        Err(GrantError::Root(Status::NotADirectory))
    );
    // `prive/<nom>` est un fichier : de même.
    let server = volume(
        &[("home/a", b"a"), ("prive/reseau", b"x")],
        1024,
        WriteOptions::default(),
    );
    assert_eq!(
        server.borrow_mut().admit(&table[1], 5),
        Err(GrantError::Root(Status::NotADirectory))
    );
    // Un dossier privé n'est jamais donné à deux appelants.
    let server = admitted();
    let thief = Admission {
        caller: 20,
        name: b"reseau",
        space: Space::Private,
        quota: Quota {
            bytes: 4096,
            objects: 1,
        },
        adopt: vec![],
        keys: false,
    };
    assert_eq!(server.borrow_mut().admit(&thief, 5), Err(GrantError::Taken));
    assert_eq!(
        raw(&server, 20, [7, 0, 0, 0], b""),
        [Status::Denied.code(), 0, 0, 0]
    );
    // Réadmis sous le même rang et le même nom : rien ne change.
    let again = parse_table(TABLE).unwrap();
    server.borrow_mut().admit(&again[1], 5).unwrap();
    let mut reseau = client(&server, RESEAU);
    assert_eq!(names(&mut reseau, b""), [".reseau"]);
}

/// Un volume qui ment : l'entrée `lien` de `home` est un lien dont
/// l'identifiant est celui du dossier privé de `reseau`, comme si le
/// volume l'avait résolu. Le service ne doit jamais le traverser.
struct Linked {
    inner: ArdoiseVolume<MemDevice>,
    home: u64,
    target: u64,
}

impl Volume for Linked {
    fn root(&self) -> u64 {
        self.inner.root()
    }
    fn lookup(&mut self, dir: u64, name: &[u8]) -> Result<(u64, Kind), Status> {
        if dir == self.home && name == b"lien" {
            return Ok((self.target, Kind::Link));
        }
        self.inner.lookup(dir, name)
    }
    fn stat(&mut self, id: u64) -> Result<Metadata, Status> {
        self.inner.stat(id)
    }
    fn read(&mut self, id: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Status> {
        self.inner.read(id, offset, buf)
    }
    fn next(
        &mut self,
        dir: u64,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<(usize, u64)>, Status> {
        self.inner.next(dir, after, name)
    }
    fn create(&mut self, dir: u64, name: &[u8], kind: Kind, now: u64) -> Result<u64, Status> {
        self.inner.create(dir, name, kind, now)
    }
    fn account(
        &mut self,
        owner: &[u8],
        dirs: &[(u64, &[u8])],
        quota: Quota,
        guard: bool,
        taken: &[u32],
        now: u64,
    ) -> Result<Account, Status> {
        self.inner.account(owner, dirs, quota, guard, taken, now)
    }
    fn write(&mut self, id: u64, offset: u64, data: &[u8], now: u64) -> Result<(), Status> {
        self.inner.write(id, offset, data, now)
    }
    fn truncate(&mut self, id: u64, size: u64, now: u64) -> Result<(), Status> {
        self.inner.truncate(id, size, now)
    }
    fn remove(&mut self, dir: u64, name: &[u8], now: u64) -> Result<(), Status> {
        self.inner.remove(dir, name, now)
    }
    fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
        now: u64,
    ) -> Result<(), Status> {
        self.inner.rename(from, to, replace, now)
    }
    fn read_link(&mut self, id: u64, buf: &mut [u8]) -> Result<usize, Status> {
        if id == self.target {
            let target = b"../prive/reseau";
            buf[..target.len()].copy_from_slice(target);
            return Ok(target.len());
        }
        self.inner.read_link(id, buf)
    }
    fn sync(&mut self) -> Result<u64, Status> {
        self.inner.sync()
    }
}

#[test]
fn a_link_never_leads_into_a_private_folder() {
    let mut device = MemDevice::new(1024);
    let options = BuildOptions {
        total_blocks: 1024,
        uuid: [7; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &tree(BEFORE), &options).unwrap();
    let mut inner = ArdoiseVolume::new(FsWriter::mount(device, WriteOptions::default()).unwrap());
    let root = inner.root();
    let home = inner.lookup(root, b"home").unwrap().0;
    // Le dossier privé de `reseau`, fait d'abord par une admission.
    let mut first = Server::new(inner);
    let table = parse_table(TABLE).unwrap();
    for admission in &table {
        first.admit(admission, 5).unwrap();
    }
    assert_eq!(first.adopt(RESEAU, b".reseau", 5), Ok(Adoption::Moved));
    let mut inner = first.into_volume();
    let prive = inner.lookup(root, b"prive").unwrap().0;
    let target = inner.lookup(prive, b"reseau").unwrap().0;
    let server = Rc::new(RefCell::new(Server::new(Linked {
        inner,
        home,
        target,
    })));
    for admission in &table {
        server.borrow_mut().admit(admission, 5).unwrap();
    }
    server.borrow_mut().account(&table, 5);
    server.borrow_mut().allow_derive(0);
    let mut out = [0; DATA_MAX];
    let mut ask = |words: Words, data: &[u8]| {
        server
            .borrow_mut()
            .serve(BUREAU, words, data, 0, &mut out)
            .0[0]
    };
    let not_dir = Status::NotADirectory.code();
    let not_file = Status::NotAFile.code();
    // Traverser le lien : jamais.
    assert_eq!(ask([7, 0, 0, 0], b"lien/.reseau"), not_dir);
    assert_eq!(ask([1, 0, 0, 0], b"lien/.reseau"), not_dir);
    assert_eq!(ask([12, 0, 0, 0], b"lien/.reseau"), not_dir);
    assert_eq!(ask([10, 0, 0, 0], b"lien/.reseau"), not_dir);
    assert_eq!(ask([8, 0, 0, 0], b"lien/neuf"), not_dir);
    assert_eq!(ask([13, 0, 0, 0], b"lien"), not_dir);
    assert_eq!(ask([13, 0, 0, 0], b"lien/x"), not_dir);
    assert_eq!(ask([9, 12, 0, 0], b"lien/.reseauvole"), not_dir);
    // L'ouvrir : ni comme dossier, ni comme fichier.
    assert_eq!(ask([1, 8, 0, 0], b"lien"), not_dir);
    assert_eq!(ask([1, 0, 0, 0], b"lien"), not_file);
    // Sa cible se lit, comme une donnée.
    assert_eq!(ask([12, 0, 0, 0], b"lien"), 0);
    // Le fichier de `reseau` est toujours à lui, à sa place.
    let mut out = [0; DATA_MAX];
    let (words, _) = server
        .borrow_mut()
        .serve(RESEAU, [7, 0, 0, 0], b".reseau", 0, &mut out);
    assert_eq!(words[..3], [0, 1, 21]);
}

/// Constat A9 de l'audit du 2026-12-24 : la réserve de poignées dérivées
/// ne revenait jamais. Un client qui redemande son dossier privé à chaque
/// démarrage, sans renoncer à l'ancienne poignée, n'y avait plus droit à la
/// dix-septième fois. Une poignée privée redemandée **remplace** la
/// précédente, qui est révoquée.
#[test]
fn a_private_folder_asked_again_replaces_the_handle_before() {
    let server = admitted();
    let mut bureau = client(&server, BUREAU);
    let first = bureau.private(true).unwrap();
    let mut last = first;
    for _ in 0..40 {
        last = bureau.private(true).unwrap();
    }
    assert_ne!(first, last);
    // La première ne vaut plus rien, la dernière sert.
    refused(
        client(&server, first).open(b"", ardoise_proto::OpenFlags::DIRECTORY),
        Status::Denied,
    );
    assert!(names(&mut client(&server, last), b"").is_empty());
    // Les remplacées sont rendues au noyau pour être révoquées.
    let mut revoked = Vec::new();
    while let Some(tag) = server.borrow_mut().take_revoked() {
        revoked.push(tag);
    }
    assert!(revoked.contains(&first));
    assert_eq!(revoked.len(), 40);
    // Ce qui descendait de la remplacée part avec elle.
    let child = client(&server, last).derive(b"", false).unwrap();
    let newer = bureau.private(true).unwrap();
    refused(
        client(&server, child).open(b"", ardoise_proto::OpenFlags::DIRECTORY),
        Status::Denied,
    );
    assert!(names(&mut client(&server, newer), b"").is_empty());
}

/// A9, la réserve : des applications complices qui prennent chacune toutes
/// les poignées auxquelles elles ont droit n'en privent aucune autre.
/// Chaque appelant nommé a sa réserve.
#[test]
fn the_reserve_of_one_caller_is_not_taken_by_the_others() {
    use ardoise_serve::DERIVED_PER_ORIGIN;
    const MANY: &[u8] = b"1:a:partage:1M/64;2:b:partage:1M/64;3:c:partage:1M/64;\
4:d:partage:1M/64;5:e:partage:1M/64;14:reseau:prive:64K/16";
    let server = volume(BEFORE, 1024, WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        s.allow_derive(0);
        let table = parse_table(MANY).unwrap();
        for admission in &table {
            s.admit(admission, 5).unwrap();
        }
        assert!(s.account(&table, 5).iter().all(|a| a.result.is_ok()));
    }
    for caller in 1..=5 {
        let mut c = client(&server, caller);
        for _ in 0..DERIVED_PER_ORIGIN {
            c.derive(b"", false).unwrap();
        }
        // Sa réserve est pleine, pour lui seul.
        refused(c.derive(b"", false), Status::Limit);
    }
    let tag = client(&server, RESEAU).private(false).unwrap();
    assert!(names(&mut client(&server, tag), b"").is_empty());
    client(&server, RESEAU).derive(b"", false).unwrap();
}
