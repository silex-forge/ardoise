//! Le service entier sur l'hôte : le client d'`ardoise-proto` parle au
//! serveur par un transport en mémoire, sur un volume Ardoise en mémoire.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use ardoise_core::{
    BuildOptions, Dir, Entry, Filesystem, FsWriter, MemDevice, WriteOptions, build,
};
use ardoise_format::validate_name;
use ardoise_proto::{
    Client, DATA_MAX, Error, HANDLES_MAX, Handle, Kind, Link, NAME_MAX, OpenFlags, Status, Words,
    valid_name,
};
use ardoise_serve::{ArdoiseVolume, CLIENTS_MAX, GRANTS_MAX, GrantError, Server, Volume};

type Shared = Rc<RefCell<Server<ArdoiseVolume<MemDevice>>>>;

/// Transport en mémoire : l'appelant `caller`, à une horloge qui avance.
struct Loop {
    server: Shared,
    caller: u64,
}

impl Link for Loop {
    type Error = ();

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), ()> {
        Ok(self
            .server
            .borrow_mut()
            .serve(self.caller, words, data, 1_000, reply))
    }
}

fn tree(spec: &[(&str, &[u8])]) -> Dir {
    let mut root = Dir::new();
    for (path, content) in spec {
        let mut dir = &mut root;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() {
                continue;
            }
            if parts.peek().is_none() {
                dir.entries
                    .insert(part.as_bytes().to_vec(), Entry::File(content.to_vec()));
            } else {
                let entry = dir
                    .entries
                    .entry(part.as_bytes().to_vec())
                    .or_insert_with(|| Entry::Dir(Dir::new()));
                let Entry::Dir(next) = entry else {
                    panic!("{path}")
                };
                dir = next;
            }
        }
    }
    root
}

fn volume(spec: &[(&str, &[u8])], blocks: u64, options: WriteOptions) -> Shared {
    let mut device = MemDevice::new(blocks);
    let build_options = BuildOptions {
        total_blocks: blocks,
        uuid: [7; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &tree(spec), &build_options).unwrap();
    let writer = FsWriter::mount(device, options).unwrap();
    Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(writer))))
}

const SPEC: &[(&str, &[u8])] = &[
    ("home/lisezmoi.txt", b"bonjour"),
    ("home/docs/a.txt", b"a"),
    ("autre/secret.txt", b"secret"),
    ("system/config", b"x"),
];

/// Volume d'essai : l'appelant 1 tient `home`, l'appelant 2 `autre`,
/// l'appelant 3 `home` en lecture seule.
fn world() -> Shared {
    let server = volume(SPEC, 1024, WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        s.grant(1, b"home", true).unwrap();
        s.grant(2, b"autre", true).unwrap();
        s.grant(3, b"home", false).unwrap();
    }
    server
}

fn client(server: &Shared, caller: u64) -> Client<Loop> {
    Client::new(Loop {
        server: Rc::clone(server),
        caller,
    })
}

fn refused<T: std::fmt::Debug>(result: Result<T, Error<()>>, status: Status) {
    assert_eq!(result.err(), Some(Error::Refused(status)));
}

const RW: OpenFlags = OpenFlags::WRITE;
const NEW: OpenFlags = OpenFlags::WRITE.union(OpenFlags::CREATE);

fn names(c: &mut Client<Loop>, path: &[u8]) -> Vec<String> {
    let dir = c.open(path, OpenFlags::DIRECTORY).unwrap().handle;
    let mut out = Vec::new();
    let mut name = [0; NAME_MAX];
    let mut after = Vec::new();
    while let Some(entry) = c.next_entry(dir, &after, &mut name).unwrap() {
        after = name[..entry.len].to_vec();
        out.push(String::from_utf8(after.clone()).unwrap());
    }
    c.close(dir).unwrap();
    out
}

fn content(c: &mut Client<Loop>, path: &[u8]) -> Vec<u8> {
    let opened = c.open(path, OpenFlags::READ).unwrap();
    let mut buf = vec![0; opened.size as usize + 10];
    let n = c.read(opened.handle, 0, &mut buf).unwrap();
    c.close(opened.handle).unwrap();
    buf.truncate(n);
    buf
}

#[test]
fn a_client_creates_reads_renames_and_removes() {
    let server = world();
    let mut c = client(&server, 1);
    assert_eq!(names(&mut c, b""), ["docs", "lisezmoi.txt"]);
    assert_eq!(content(&mut c, b"lisezmoi.txt"), b"bonjour");

    let data: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
    let opened = c.open(b"docs/neuf.bin", NEW).unwrap();
    assert_eq!((opened.kind, opened.size), (Kind::File, 0));
    c.write(opened.handle, 0, &data).unwrap();
    let meta = c.stat(opened.handle).unwrap();
    assert_eq!((meta.kind, meta.size), (Kind::File, 5000));
    // L'heure du service, que le cœur fait avancer d'une modification à
    // l'autre.
    assert!((1_000..1_100).contains(&meta.modified), "{}", meta.modified);
    // Lecture à cheval sur la fin, puis au-delà.
    let mut buf = [0; 300];
    assert_eq!(c.read(opened.handle, 4900, &mut buf), Ok(100));
    assert_eq!(&buf[..100], &data[4900..]);
    assert_eq!(c.read(opened.handle, 5000, &mut buf), Ok(0));
    assert_eq!(c.read(opened.handle, 9000, &mut buf), Ok(0));
    c.close(opened.handle).unwrap();
    assert_eq!(content(&mut c, b"docs/neuf.bin"), data);

    c.make_dir(b"docs/sous").unwrap();
    c.rename(b"docs/neuf.bin", b"docs/sous/vieux.bin", false)
        .unwrap();
    refused(c.stat_path(b"docs/neuf.bin"), Status::NotFound);
    assert_eq!(c.stat_path(b"docs/sous/vieux.bin").unwrap().size, 5000);
    assert_eq!(c.stat_path(b"docs/sous").unwrap().kind, Kind::Directory);
    assert_eq!(names(&mut c, b"docs"), ["a.txt", "sous"]);

    refused(c.remove(b"docs/sous"), Status::NotEmpty);
    c.remove(b"docs/sous/vieux.bin").unwrap();
    c.remove(b"docs/sous").unwrap();
    assert_eq!(names(&mut c, b"docs"), ["a.txt"]);

    // La validation rend durable : le volume remonté montre la même chose.
    let before = c.sync().unwrap();
    c.make_dir(b"garde").unwrap();
    let after = c.sync().unwrap();
    assert_eq!(after, before + 1);
    assert_eq!(c.sync(), Ok(after));
    drop(c);
    let device = Rc::try_unwrap(server)
        .unwrap()
        .into_inner()
        .into_volume()
        .into_writer()
        .into_device();
    let fs = Filesystem::mount(device).unwrap();
    let mut budget = ardoise_core::Budget::new(1000);
    assert!(fs.resolve(b"/home/garde", &mut budget).is_ok());
    assert!(fs.resolve(b"/home/docs/sous", &mut budget).is_err());
}

#[test]
fn a_client_sees_only_its_subtree() {
    let server = world();
    let mut one = client(&server, 1);
    let mut two = client(&server, 2);
    assert_eq!(names(&mut two, b""), ["secret.txt"]);
    refused(one.stat_path(b"secret.txt"), Status::NotFound);
    refused(one.stat_path(b"autre"), Status::NotFound);
    refused(one.stat_path(b"home"), Status::NotFound);
    refused(two.open(b"lisezmoi.txt", OpenFlags::READ), Status::NotFound);
    // Le même nom chez l'un et chez l'autre : deux fichiers.
    let a = one.open(b"meme", NEW).unwrap().handle;
    one.write(a, 0, b"un").unwrap();
    let b = two.open(b"meme", NEW).unwrap().handle;
    two.write(b, 0, b"deux").unwrap();
    assert_eq!(content(&mut one, b"meme"), b"un");
    assert_eq!(content(&mut two, b"meme"), b"deux");

    // Aucun chemin ne remonte, même envoyé sans passer par le client.
    let mut out = [0; DATA_MAX];
    let mut raw =
        |words: Words, data: &[u8]| server.borrow_mut().serve(1, words, data, 0, &mut out).0;
    for path in [
        b"..".as_slice(),
        b"../autre/secret.txt",
        b"docs/../../autre",
        b"/autre",
        b"/",
        b"./x",
        b"docs//a.txt",
        b"docs/",
    ] {
        assert_eq!(raw([7, 0, 0, 0], path), [8, 0, 0, 0], "{path:?}");
        assert_eq!(raw([1, 0, 0, 0], path), [8, 0, 0, 0], "{path:?}");
        assert_eq!(raw([10, 0, 0, 0], path), [8, 0, 0, 0], "{path:?}");
    }
    assert_eq!(raw([9, 1, 0, 0], b"a../x"), [8, 0, 0, 0]);
}

#[test]
fn an_unknown_caller_is_denied_unless_others_are_granted() {
    let server = world();
    let mut stranger = client(&server, 99);
    refused(stranger.stat_path(b""), Status::Denied);
    refused(stranger.open(b"", OpenFlags::DIRECTORY), Status::Denied);
    refused(stranger.sync(), Status::Denied);
    refused(stranger.make_dir(b"x"), Status::Denied);
    // Une demande mal formée est dite mal formée, pas « refusée ».
    let mut out = [0; DATA_MAX];
    assert_eq!(
        server
            .borrow_mut()
            .serve(99, [0, 0, 0, 0], b"", 0, &mut out),
        ([1, 0, 0, 0], 0)
    );

    server
        .borrow_mut()
        .grant_others(b"home/docs", false)
        .unwrap();
    assert_eq!(names(&mut stranger, b""), ["a.txt"]);
    refused(stranger.make_dir(b"x"), Status::Denied);
    // Un appelant nommé garde son propre droit.
    assert_eq!(names(&mut client(&server, 2), b""), ["secret.txt"]);
}

#[test]
fn a_grant_names_a_directory_and_grants_are_bounded() {
    let server = world();
    let mut s = server.borrow_mut();
    assert_eq!(
        s.grant(5, b"absent", true),
        Err(GrantError::Root(Status::NotFound))
    );
    assert_eq!(
        s.grant(5, b"home/lisezmoi.txt", true),
        Err(GrantError::Root(Status::NotADirectory))
    );
    assert_eq!(
        s.grant_others(b"../home", true),
        Err(GrantError::Root(Status::InvalidName))
    );
    for caller in 10..10 + (GRANTS_MAX as u64 - 3) {
        s.grant(caller, b"", false).unwrap();
    }
    assert_eq!(s.grant(100, b"", false), Err(GrantError::Full));
    // Remplacer un droit existant reste permis.
    s.grant(3, b"autre", false).unwrap();
    drop(s);
    assert_eq!(names(&mut client(&server, 3), b""), ["secret.txt"]);
    // Le volume entier, pour qui en a le droit.
    assert_eq!(
        names(&mut client(&server, 10), b""),
        ["autre", "home", "system"]
    );
}

#[test]
fn a_read_only_client_changes_nothing() {
    let server = world();
    let mut reader = client(&server, 3);
    assert_eq!(content(&mut reader, b"lisezmoi.txt"), b"bonjour");
    refused(reader.open(b"lisezmoi.txt", RW), Status::Denied);
    refused(reader.open(b"neuf", NEW), Status::Denied);
    refused(reader.make_dir(b"d"), Status::Denied);
    refused(reader.remove(b"lisezmoi.txt"), Status::Denied);
    refused(reader.rename(b"lisezmoi.txt", b"x", false), Status::Denied);
    assert_eq!(names(&mut reader, b""), ["docs", "lisezmoi.txt"]);
    assert_eq!(reader.sync(), Ok(1));

    // Une poignée ouverte en lecture n'écrit pas, même chez un client qui
    // en a le droit.
    let mut writer = client(&server, 1);
    let read = writer
        .open(b"lisezmoi.txt", OpenFlags::READ)
        .unwrap()
        .handle;
    refused(writer.write(read, 0, b"x"), Status::Denied);
    refused(writer.truncate(read, 0), Status::Denied);
    assert_eq!(content(&mut writer, b"lisezmoi.txt"), b"bonjour");
}

#[test]
fn open_flags_decide_what_is_opened() {
    let server = world();
    let mut c = client(&server, 1);
    refused(c.open(b"absent", OpenFlags::READ), Status::NotFound);
    refused(c.open(b"absent", RW), Status::NotFound);
    refused(c.open(b"absent/x", NEW), Status::NotFound);
    refused(c.open(b"lisezmoi.txt/x", NEW), Status::NotADirectory);
    refused(c.open(b"docs", OpenFlags::READ), Status::NotAFile);
    refused(c.open(b"", NEW), Status::NotAFile);
    refused(
        c.open(b"lisezmoi.txt", OpenFlags::DIRECTORY),
        Status::NotADirectory,
    );
    refused(
        c.open(b"lisezmoi.txt", NEW.union(OpenFlags::EXCLUSIVE)),
        Status::Exists,
    );
    refused(
        c.open(b"docs", NEW.union(OpenFlags::EXCLUSIVE)),
        Status::Exists,
    );
    assert_eq!(content(&mut c, b"lisezmoi.txt"), b"bonjour");
    // Créer n'écrase pas ; vider, si.
    let kept = c.open(b"lisezmoi.txt", NEW).unwrap();
    assert_eq!(kept.size, 7);
    let emptied = c
        .open(b"lisezmoi.txt", RW.union(OpenFlags::TRUNCATE))
        .unwrap();
    assert_eq!(emptied.size, 0);
    assert_eq!(c.stat(kept.handle).unwrap().size, 0);
    let fresh = c.open(b"neuf", NEW.union(OpenFlags::EXCLUSIVE)).unwrap();
    assert_eq!(fresh.size, 0);
    c.truncate(fresh.handle, 3).unwrap();
    assert_eq!(content(&mut c, b"neuf"), [0, 0, 0]);
    let dir = c.open(b"docs", OpenFlags::DIRECTORY).unwrap();
    assert_eq!((dir.kind, dir.size), (Kind::Directory, 1));
}

#[test]
fn handles_are_bounded_private_and_never_reborn() {
    let server = world();
    let mut c = client(&server, 1);
    let mut held = Vec::new();
    for _ in 0..HANDLES_MAX {
        held.push(c.open(b"lisezmoi.txt", OpenFlags::READ).unwrap().handle);
    }
    refused(
        c.open(b"lisezmoi.txt", OpenFlags::READ),
        Status::TooManyHandles,
    );
    // Refusée faute de case, une ouverture ne crée ni ne vide rien.
    refused(c.open(b"jamais", NEW), Status::TooManyHandles);
    refused(c.stat_path(b"jamais"), Status::NotFound);
    refused(
        c.open(b"lisezmoi.txt", RW.union(OpenFlags::TRUNCATE)),
        Status::TooManyHandles,
    );
    assert_eq!(c.stat_path(b"lisezmoi.txt").unwrap().size, 7);

    // Toutes distinctes ; celle d'un autre client ne vaut rien.
    let mut sorted: Vec<u32> = held.iter().map(|h| h.raw()).collect();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), HANDLES_MAX);
    let mut other = client(&server, 3);
    refused(other.stat(held[0]), Status::BadHandle);
    refused(other.close(held[0]), Status::BadHandle);
    assert!(c.stat(held[0]).is_ok());

    // Fermée, une poignée ne revaut jamais, même quand sa case ressert.
    let old = held[5];
    c.close(old).unwrap();
    refused(c.close(old), Status::BadHandle);
    let new = c.open(b"docs", OpenFlags::DIRECTORY).unwrap().handle;
    assert_ne!(new, old);
    assert_eq!(new.raw() & 0xFF, old.raw() & 0xFF);
    refused(c.stat(old), Status::BadHandle);
    let mut buf = [0; 4];
    refused(c.read(old, 0, &mut buf), Status::BadHandle);
    // Poignées inventées.
    for raw in [1, 0x100, 0xFF, 17, new.raw() + 1, new.raw() ^ 0x100] {
        refused(c.stat(Handle::new(raw).unwrap()), Status::BadHandle);
    }
    // Chaque genre de poignée a ses opérations.
    refused(c.read(new, 0, &mut buf), Status::NotAFile);
    let mut name = [0; NAME_MAX];
    refused(c.next_entry(held[0], b"", &mut name), Status::NotADirectory);
}

#[test]
fn clients_holding_handles_are_bounded() {
    let server = world();
    server.borrow_mut().grant_others(b"home", false).unwrap();
    let mut clients: Vec<Client<Loop>> = (0..=CLIENTS_MAX as u64)
        .map(|i| client(&server, 200 + i))
        .collect();
    let mut handles = Vec::new();
    for c in &mut clients[..CLIENTS_MAX] {
        handles.push(c.open(b"", OpenFlags::DIRECTORY).unwrap().handle);
    }
    let last = &mut clients[CLIENTS_MAX];
    refused(last.open(b"", OpenFlags::DIRECTORY), Status::TooManyHandles);
    // Sans poignée, il est servi quand même.
    assert!(last.stat_path(b"lisezmoi.txt").is_ok());
    // Un client qui ferme tout rend sa place.
    clients[2].close(handles[2]).unwrap();
    let late = clients[CLIENTS_MAX]
        .open(b"", OpenFlags::DIRECTORY)
        .unwrap();
    assert!(clients[CLIENTS_MAX].stat(late.handle).is_ok());
    // Les poignées des autres valent toujours.
    assert!(clients[7].stat(handles[7]).is_ok());
    assert!(clients[0].stat(handles[0]).is_ok());
}

#[test]
fn a_handle_follows_its_object() {
    let server = world();
    let mut c = client(&server, 1);
    let file = c.open(b"docs/a.txt", RW).unwrap().handle;
    c.rename(b"docs/a.txt", b"b.txt", false).unwrap();
    c.write(file, 1, b"z").unwrap();
    assert_eq!(content(&mut c, b"b.txt"), b"az");
    c.remove(b"b.txt").unwrap();
    refused(c.stat(file), Status::NotFound);
    refused(c.write(file, 0, b"x"), Status::NotFound);
    c.close(file).unwrap();
}

#[test]
fn refusals_of_the_volume_are_typed_and_without_effect() {
    let server = world();
    let mut c = client(&server, 1);
    refused(c.make_dir(b"docs"), Status::Exists);
    refused(c.make_dir(b"absent/x"), Status::NotFound);
    refused(c.make_dir(b"lisezmoi.txt/x"), Status::NotADirectory);
    refused(c.remove(b"absent"), Status::NotFound);
    refused(c.rename(b"absent", b"x", false), Status::NotFound);
    refused(
        c.rename(b"lisezmoi.txt", b"docs/a.txt", false),
        Status::Exists,
    );
    c.make_dir(b"docs/in").unwrap();
    refused(
        c.rename(b"docs", b"docs/in/docs", false),
        Status::InvalidMove,
    );
    c.rename(b"lisezmoi.txt", b"docs/a.txt", true).unwrap();
    assert_eq!(content(&mut c, b"docs/a.txt"), b"bonjour");
    let file = c.open(b"docs/a.txt", RW).unwrap().handle;
    refused(c.truncate(file, u64::MAX), Status::TooLarge);
    assert_eq!(names(&mut c, b""), ["docs"]);
    assert_eq!(names(&mut c, b"docs"), ["a.txt", "in"]);
}

#[test]
fn a_full_volume_refuses_and_still_removes() {
    // Sous Miri, une validation tous les trente-deux blocs au lieu de chacun
    // (une seule avant le refus, vers quarante blocs) : même
    // sens (rempli jusqu'au refus, puis vidé), bien moins de validations à
    // interpréter. Le volume est déjà le plus petit que le format permet.
    let stride = if cfg!(miri) { 32 } else { 1 };
    let server = volume(&[("home/x", b"x")], 64, WriteOptions::default());
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    let file = c.open(b"gros", NEW).unwrap().handle;
    let block = [0xABu8; 4096];
    let mut written = 0u64;
    let status = loop {
        match c.write(file, written, &block) {
            Ok(()) => written += 4096,
            Err(Error::Refused(status)) => break status,
            Err(other) => panic!("{other:?}"),
        }
        if (written / 4096).is_multiple_of(stride) {
            match c.sync() {
                Ok(_) => {}
                Err(Error::Refused(status)) => break status,
                Err(other) => panic!("{other:?}"),
            }
        }
        assert!(written < 64 * 4096, "le volume n'est jamais plein");
    };
    assert_eq!(status, Status::NoSpace);
    assert!(written > 0);
    c.close(file).unwrap();
    c.remove(b"gros").unwrap();
    c.sync().unwrap();
    assert_eq!(names(&mut c, b""), ["x"]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "1,2 Mo écrits par messages de 256 octets : hors de portée de Miri"
)]
fn pending_changes_are_committed_when_memory_runs_out() {
    let options = WriteOptions {
        max_pending: 512 << 10,
        ..WriteOptions::default()
    };
    let server = volume(&[("home/x", b"x")], 2048, options);
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    let file = c.open(b"long", NEW).unwrap().handle;
    let data: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
    // Aucune validation demandée : le service valide de lui-même.
    c.write(file, 0, &data).unwrap();
    c.close(file).unwrap();
    assert!(
        server
            .borrow()
            .volume()
            .writer()
            .committed()
            .superblock()
            .generation
            > 1
    );
    assert_eq!(content(&mut c, b"long"), data);
}

#[test]
fn a_restarted_service_knows_no_old_handle() {
    let server = world();
    let mut c = client(&server, 1);
    let old = c.open(b"lisezmoi.txt", OpenFlags::READ).unwrap().handle;
    // Le service meurt, un autre prend sa place sur un volume neuf.
    let reborn = world();
    c.link_mut().server = Rc::clone(&reborn);
    refused(c.stat(old), Status::BadHandle);
    let again = c.open(b"lisezmoi.txt", OpenFlags::READ).unwrap().handle;
    assert!(c.stat(again).is_ok());
}

#[test]
fn a_listing_survives_changes_between_two_calls() {
    let server = world();
    let mut c = client(&server, 1);
    for name in [b"b".as_slice(), b"d", b"f"] {
        c.make_dir(name).unwrap();
    }
    let dir = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let mut name = [0; NAME_MAX];
    let first = c.next_entry(dir, b"", &mut name).unwrap().unwrap();
    assert_eq!(&name[..first.len], b"b");
    // L'entrée lue disparaît, une autre naît avant, une autre après.
    c.remove(b"b").unwrap();
    c.make_dir(b"a").unwrap();
    c.make_dir(b"c").unwrap();
    let mut seen = Vec::new();
    let mut after = b"b".to_vec();
    while let Some(entry) = c.next_entry(dir, &after, &mut name).unwrap() {
        after = name[..entry.len].to_vec();
        seen.push(String::from_utf8(after.clone()).unwrap());
    }
    assert_eq!(seen, ["c", "d", "docs", "f", "lisezmoi.txt"]);
    let entry = c
        .next_entry(dir, b"lisezmoi.tx", &mut name)
        .unwrap()
        .unwrap();
    assert_eq!((entry.meta.kind, entry.meta.size), (Kind::File, 7));
}

#[test]
fn the_protocol_and_the_format_agree_on_names() {
    let long = [b'a'; 256];
    let samples: [&[u8]; 12] = [
        b"",
        b".",
        b"..",
        b"...",
        b"a",
        b"a/b",
        b"a\0b",
        &long,
        &long[..255],
        &[0xC3],
        "é".as_bytes(),
        b" ",
    ];
    let verdicts: BTreeMap<&[u8], bool> = samples
        .iter()
        .map(|name| (*name, validate_name(name).is_ok()))
        .collect();
    for (name, valid) in verdicts {
        assert_eq!(valid_name(name), valid, "{name:?}");
    }
}

/// Ce qu'un éditeur de texte demande à un fichier : écrire au milieu,
/// allonger, raccourcir, valider, remplacer par renommage. Le service est
/// jugé contre un tampon tenu à côté.
#[test]
#[cfg_attr(
    miri,
    ignore = "9 000 octets par messages de 256 et six validations : hors de portée de Miri"
)]
fn an_editor_saves_a_document_piece_by_piece() {
    let server = world();
    let mut c = client(&server, 1);
    let file = c
        .open(b"notes.txt", NEW.union(OpenFlags::EXCLUSIVE))
        .unwrap();
    assert_eq!((file.kind, file.size), (Kind::File, 0));
    let file = file.handle;
    let mut model: Vec<u8> = Vec::new();
    let check = |c: &mut Client<Loop>, model: &[u8], what: &str| {
        assert_eq!(c.stat(file).unwrap().size, model.len() as u64, "{what}");
        assert_eq!(content(c, b"notes.txt"), model, "{what}");
    };

    // Première frappe, puis une validation : la génération avance.
    model.extend_from_slice(b"Bonjour, Silex.\n");
    c.write(file, 0, &model).unwrap();
    let first = c.sync().unwrap();
    check(&mut c, &model, "premier jet");

    // Récrire quelques octets au milieu sans toucher au reste.
    c.write(file, 9, b"SILEX").unwrap();
    model[9..14].copy_from_slice(b"SILEX");
    check(&mut c, &model, "milieu");

    // Allonger à cheval sur la fin, sur un message (256) et sur un bloc
    // (4 096).
    let long: Vec<u8> = (0..9000u32).map(|i| b'a' + (i % 26) as u8).collect();
    c.write(file, 10, &long).unwrap();
    model.truncate(10);
    model.extend_from_slice(&long);
    check(&mut c, &model, "allongé");
    c.write(file, 4090, b"0123456789AB").unwrap();
    model[4090..4102].copy_from_slice(b"0123456789AB");
    check(&mut c, &model, "à cheval sur un bloc");

    // Écrire au-delà de la fin : l'intervalle se lit comme des zéros.
    let end = model.len();
    c.write(file, end as u64 + 500, b"fin").unwrap();
    model.resize(end + 500, 0);
    model.extend_from_slice(b"fin");
    check(&mut c, &model, "trou");
    let second = c.sync().unwrap();
    assert!(second > first, "générations {first} puis {second}");

    // Raccourcir : la fin disparaît, et ne revient pas en rallongeant.
    c.truncate(file, 4095).unwrap();
    model.truncate(4095);
    check(&mut c, &model, "raccourci");
    c.truncate(file, 4200).unwrap();
    model.resize(4200, 0);
    check(&mut c, &model, "rallongé par des zéros");
    c.truncate(file, 0).unwrap();
    model.clear();
    check(&mut c, &model, "vidé");
    c.write(file, 0, b"court").unwrap();
    model.extend_from_slice(b"court");
    c.close(file).unwrap();
    assert!(c.sync().unwrap() > second);
    assert_eq!(content(&mut c, b"notes.txt"), model);

    // Enregistrer à côté puis remplacer : le nom ne désigne jamais un
    // fichier à moitié écrit.
    let draft = c.open(b"notes.txt.neuf", NEW).unwrap().handle;
    c.write(draft, 0, b"version suivante\n").unwrap();
    c.close(draft).unwrap();
    refused(
        c.rename(b"notes.txt.neuf", b"notes.txt", false),
        Status::Exists,
    );
    assert_eq!(content(&mut c, b"notes.txt"), b"court");
    c.rename(b"notes.txt.neuf", b"notes.txt", true).unwrap();
    c.sync().unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), b"version suivante\n");
    refused(c.stat_path(b"notes.txt.neuf"), Status::NotFound);

    // Ouvrir en vidant : ce que fait « enregistrer » sans fichier d'à côté.
    let again = c.open(b"notes.txt", RW.union(OpenFlags::TRUNCATE)).unwrap();
    assert_eq!(again.size, 0);
    c.write(again.handle, 0, b"x").unwrap();
    c.close(again.handle).unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), b"x");
    // Une poignée ouverte en lecture n'écrit ni ne taille.
    let reader = c.open(b"notes.txt", OpenFlags::READ).unwrap().handle;
    refused(c.write(reader, 0, b"y"), Status::Denied);
    refused(c.truncate(reader, 0), Status::Denied);
    assert_eq!(content(&mut c, b"notes.txt"), b"x");
}

/// Transport qui meurt après `left` appels : le service tué en route.
struct Cut {
    link: Loop,
    left: u32,
}

impl Link for Cut {
    type Error = ();

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), ()> {
        if self.left == 0 {
            return Err(());
        }
        self.left -= 1;
        self.link.call(words, data, reply)
    }
}

const HOME: [&str; 3] = ["docs", "lisezmoi.txt", "notes.txt"];

#[test]
fn a_replacement_installs_the_whole_content_and_leaves_nothing_behind() {
    let server = world();
    let mut c = client(&server, 1);
    // Le fichier n'existe pas encore : il est créé.
    c.replace(b"notes.txt", b"un").unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), b"un");
    let long: Vec<u8> = (0..3000u32).map(|i| (i % 249) as u8).collect();
    c.replace(b"notes.txt", &long).unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), long);
    c.replace(b"notes.txt", b"").unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), b"");
    c.replace(b"docs/a.txt", b"dans un dossier").unwrap();
    assert_eq!(content(&mut c, b"docs/a.txt"), b"dans un dossier");
    assert_eq!(names(&mut c, b""), HOME);
    assert_eq!(names(&mut c, b"docs"), ["a.txt"]);

    // Le fichier d'à côté laissé par un client mort en route est repris.
    let stale = c.open(b"notes.txt.~sfs", NEW).unwrap().handle;
    c.write(stale, 0, &[9; 600]).unwrap();
    c.close(stale).unwrap();
    c.replace(b"notes.txt", b"deux").unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), b"deux");
    assert_eq!(names(&mut c, b""), HOME);

    // Refusé : rien ne change, rien ne reste.
    let mut reader = client(&server, 3);
    refused(reader.replace(b"notes.txt", b"x"), Status::Denied);
    assert!(c.replace(b"docs", b"x").is_err());
    assert_eq!(names(&mut c, b"docs"), ["a.txt"]);
    refused(c.replace(b"absent/notes.txt", b"x"), Status::NotFound);
    assert_eq!(content(&mut c, b"notes.txt"), b"deux");
    assert_eq!(names(&mut c, b""), HOME);
    // Les deux chemins du renommage tiennent ensemble dans un message :
    // 125 octets au plus pour le chemin.
    let longest = [b'n'; 125];
    c.replace(&longest, b"x").unwrap();
    assert_eq!(content(&mut c, &longest), b"x");
    assert_eq!(c.replace(&[b'n'; 126], b"x").err(), Some(Error::Unsendable));
    assert_eq!(c.replace(b"", b"x").err(), Some(Error::Unsendable));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "un volume rempli par messages de 256 octets : hors de portée de Miri"
)]
fn a_replacement_refused_by_a_full_volume_leaves_the_old_content() {
    let old = b"ancien contenu, a garder";
    let server = volume(&[("home/notes.txt", old)], 64, WriteOptions::default());
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    c.sync().unwrap();
    // Plus que le volume n'en contient : refusé en route.
    let huge = vec![0x5Au8; 64 * 4096];
    let status = match c.replace(b"notes.txt", &huge) {
        Err(Error::Refused(status)) => status,
        other => panic!("{other:?}"),
    };
    assert!(
        matches!(status, Status::NoSpace | Status::QuotaExceeded),
        "{status:?}"
    );
    assert_eq!(content(&mut c, b"notes.txt"), old);
    assert_eq!(names(&mut c, b""), ["notes.txt"]);
    // Validé ou non, c'est l'ancien ; et le volume sert encore.
    c.sync().unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), old);
    c.replace(b"notes.txt", b"nouveau").unwrap();
    c.sync().unwrap();
    assert_eq!(content(&mut c, b"notes.txt"), b"nouveau");
    assert_eq!(names(&mut c, b""), ["notes.txt"]);
}

// Ouvrir, quatre écritures, renommer, fermer : sept appels ; le
// remplacement est fait dès le sixième. Deux essais, avant et après le
// renommage, qui coûtent chacun la moitié sous Miri. Sous Miri, quatre
// coupures au lieu de neuf : à l'ouverture, au milieu des écritures, au
// renommage, et à la fermeture.

#[test]
fn a_replacement_cut_before_its_rename_leaves_the_old_content_whole() {
    let cuts: &[u32] = if cfg!(miri) {
        &[0, 3]
    } else {
        &[0, 1, 2, 3, 4]
    };
    replacement_cut(cuts);
}

#[test]
fn a_replacement_cut_from_its_rename_on_leaves_one_content_whole() {
    let cuts: &[u32] = if cfg!(miri) { &[5, 6] } else { &[5, 6, 7, 8] };
    replacement_cut(cuts);
}

/// Un remplacement coupé après `left` appels, pour chaque `left` : l'ancien
/// contenu entier tant que le renommage n'est pas fait, le nouveau ensuite.
fn replacement_cut(cuts: &[u32]) {
    let new = vec![7u8; 1000];
    let mut verdicts = Vec::new();
    for &left in cuts {
        let server = world();
        client(&server, 1).replace(b"notes.txt", b"ancien").unwrap();
        let mut cut = Client::new(Cut {
            link: Loop {
                server: Rc::clone(&server),
                caller: 1,
            },
            left,
        });
        let result = cut.replace(b"notes.txt", &new);
        // Un autre client, après la mort du premier.
        let mut c = client(&server, 1);
        match result {
            Ok(()) => assert_eq!(content(&mut c, b"notes.txt"), new),
            Err(Error::Link(())) => {
                assert_eq!(content(&mut c, b"notes.txt"), b"ancien", "{left} appels");
            }
            other => panic!("{other:?}"),
        }
        verdicts.push(result.is_ok());
        // Ce qui traîne est repris au remplacement suivant.
        c.replace(b"notes.txt", b"ensuite").unwrap();
        assert_eq!(content(&mut c, b"notes.txt"), b"ensuite");
        assert_eq!(names(&mut c, b""), HOME);
    }
    let expected: Vec<bool> = cuts.iter().map(|&left| left >= 6).collect();
    assert_eq!(verdicts, expected);
}

#[test]
fn what_a_dead_replacement_left_is_hidden_then_swept() {
    let server = world();
    let mut c = client(&server, 1);
    let mut reader = client(&server, 3);
    // Vingt restes que plus personne ne tient, dont un dans un sous-dossier.
    for i in 0..19 {
        let path = format!("reste-{i:02}.txt.~sfs");
        let file = c.open(path.as_bytes(), NEW).unwrap().handle;
        c.write(file, 0, b"a moitie").unwrap();
        c.close(file).unwrap();
    }
    let file = c.open(b"docs/a.txt.~sfs", NEW).unwrap().handle;
    c.close(file).unwrap();
    assert!(c.stat_path(b"reste-07.txt.~sfs").is_ok());
    // Une liste les tait, même demandée par qui ne peut pas écrire…
    assert_eq!(names(&mut reader, b""), ["docs", "lisezmoi.txt"]);
    assert_eq!(names(&mut reader, b"docs"), ["a.txt"]);
    // … et ils n'y sont plus.
    for i in 0..19 {
        let path = format!("reste-{i:02}.txt.~sfs");
        refused(c.stat_path(path.as_bytes()), Status::NotFound);
    }
    refused(c.stat_path(b"docs/a.txt.~sfs"), Status::NotFound);

    // Un remplacement en cours, lui, est tenu par une poignée : tu, mais
    // laissé, par qui que ce soit qui liste.
    let mut other = client(&server, 2);
    let live = c.open(b"notes.txt.~sfs", NEW).unwrap().handle;
    c.write(live, 0, b"en cours").unwrap();
    assert_eq!(names(&mut reader, b""), ["docs", "lisezmoi.txt"]);
    assert_eq!(names(&mut other, b""), ["secret.txt"]);
    assert_eq!(c.stat(live).unwrap().size, 8);
    c.rename(b"notes.txt.~sfs", b"notes.txt", true).unwrap();
    c.close(live).unwrap();
    assert_eq!(names(&mut reader, b""), HOME);
    assert_eq!(content(&mut c, b"notes.txt"), b"en cours");

    // Seuls les fichiers au nom réservé : un dossier, un nom qui contient
    // le suffixe sans finir par lui, restent.
    c.make_dir(b"dossier.~sfs").unwrap();
    let kept = c.open(b"a.~sfs.txt", NEW).unwrap().handle;
    c.close(kept).unwrap();
    assert_eq!(
        names(&mut reader, b""),
        [
            "a.~sfs.txt",
            "docs",
            "dossier.~sfs",
            "lisezmoi.txt",
            "notes.txt"
        ]
    );
}

#[test]
fn a_directory_full_of_held_replacements_is_a_limit_not_a_loop() {
    let server = world();
    server.borrow_mut().grant_others(b"home", true).unwrap();
    // Plus de restes tenus qu'une demande n'en tait : cinq clients, seize
    // poignées chacun.
    let mut clients: Vec<Client<Loop>> = (10..15).map(|caller| client(&server, caller)).collect();
    for (i, c) in clients.iter_mut().enumerate() {
        for j in 0..HANDLES_MAX {
            let path = format!("x-{i}-{j:02}.~sfs");
            c.open(path.as_bytes(), NEW).unwrap();
        }
    }
    let mut c = client(&server, 1);
    let dir = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let mut name = [0; NAME_MAX];
    // `docs`, `lisezmoi.txt`, puis les quatre-vingts restes tenus.
    let first = c.next_entry(dir, b"", &mut name).unwrap().unwrap();
    assert_eq!(&name[..first.len], b"docs");
    let second = c.next_entry(dir, b"docs", &mut name).unwrap().unwrap();
    assert_eq!(&name[..second.len], b"lisezmoi.txt");
    refused(c.next_entry(dir, b"lisezmoi.txt", &mut name), Status::Limit);
    // Rien n'a été retiré : ils sont tenus.
    assert!(c.stat_path(b"x-0-00.~sfs").is_ok());
    assert!(c.stat_path(b"x-4-15.~sfs").is_ok());
}

#[test]
fn a_volume_without_links_reads_none() {
    // Par le protocole, un fichier n'est pas un lien…
    let server = world();
    let mut c = client(&server, 1);
    let mut target = [0u8; DATA_MAX];
    refused(c.read_link(b"lisezmoi.txt", &mut target), Status::NotALink);
    // … et le volume lui-même, interrogé sans passer par le service, n'en
    // connaît aucun.
    let mut device = MemDevice::new(64);
    let options = BuildOptions {
        total_blocks: 64,
        uuid: [7; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &tree(&[("a", b"a")]), &options).unwrap();
    let writer = FsWriter::mount(device, WriteOptions::default()).unwrap();
    let mut volume = ArdoiseVolume::new(writer);
    let root = volume.root();
    let (id, kind) = volume.lookup(root, b"a").unwrap();
    assert_eq!(kind, Kind::File);
    assert_eq!(volume.read_link(id, &mut target), Err(Status::NotALink));
    assert_eq!(target, [0u8; DATA_MAX]);
}
