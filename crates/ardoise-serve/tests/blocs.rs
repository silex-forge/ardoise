//! Gros fichiers, dates et espace au service (0.20.0) : écriture sous un
//! nom d'à côté puis installation atomique, copie côté service par
//! tranches, dates de création et de modification, espace du compte.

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

use ardoise_core::{FsWriter, WriteOptions};
use ardoise_proto::{COPY_MAX, Client, DATA_MAX, Kind, Link, OpenFlags, Status, Words};
use ardoise_serve::{ArdoiseVolume, Server, parse_table};
use common::*;

/// Transport qui compte ses messages.
struct Counting {
    inner: Loop,
    calls: Rc<RefCell<u64>>,
}

impl Link for Counting {
    type Error = ();

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), ()> {
        *self.calls.borrow_mut() += 1;
        self.inner.call(words, data, reply)
    }
}

fn counting(server: &Shared, caller: u64) -> (Client<Counting>, Rc<RefCell<u64>>) {
    let calls = Rc::new(RefCell::new(0));
    let link = Counting {
        inner: Loop {
            server: Rc::clone(server),
            caller,
        },
        calls: Rc::clone(&calls),
    };
    (Client::new(link), calls)
}

/// Taille d'essai : divisée par 16 sous Miri, où chaque message de 256
/// octets coûte cher ; toujours au-delà des 3 072 octets en ligne, pour
/// passer par les étendues. Mêmes assertions, à l'échelle.
const fn scaled(len: usize) -> usize {
    if cfg!(miri) { len / 16 } else { len }
}

fn pattern(len: usize, seed: u32) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(197) ^ seed.wrapping_mul(41) ^ (i >> 9)) as u8)
        .collect()
}

/// Écrit `data` dans `path` (créé), par messages de 256 octets.
fn put(c: &mut Client<Loop>, path: &[u8], data: &[u8]) {
    let opened = c.open(path, NEW.union(OpenFlags::EXCLUSIVE)).unwrap();
    c.write(opened.handle, 0, data).unwrap();
    c.close(opened.handle).unwrap();
}

#[test]
fn dates_come_from_the_service_clock_and_show_in_listings() {
    let server = world();
    let mut c = client(&server, 1);
    // Construit à l'heure 1 : la date de la construction.
    let meta = c.stat_path(b"lisezmoi.txt").unwrap();
    assert_eq!((meta.created, meta.modified), (Some(1), Some(1)));
    // Créé à l'heure du transport (1 000).
    put(&mut c, b"neuf.txt", b"n");
    let meta = c.stat_path(b"neuf.txt").unwrap();
    assert_eq!((meta.created, meta.modified), (Some(1_000), Some(1_000)));
    // Le dossier qui l'a reçu est modifié à cette heure.
    let home = c.stat_path(b"").unwrap();
    assert_eq!((home.created, home.modified), (Some(1), Some(1_000)));
    // La liste les dit aussi.
    let dir = c.open(b"", OpenFlags::DIRECTORY).unwrap().handle;
    let mut name = [0; ardoise_proto::NAME_MAX];
    let mut after = Vec::new();
    let mut seen = Vec::new();
    while let Some(entry) = c.next_entry(dir, &after, &mut name).unwrap() {
        after = name[..entry.len].to_vec();
        seen.push((after.clone(), entry.meta.created, entry.meta.modified));
    }
    assert!(seen.contains(&(b"neuf.txt".to_vec(), Some(1_000), Some(1_000))));
    assert!(seen.contains(&(b"lisezmoi.txt".to_vec(), Some(1), Some(1))));
}

#[test]
fn a_service_without_utc_time_writes_unknown_dates() {
    let server = world();
    let mut reply = [0; DATA_MAX];
    let mut out = [0; DATA_MAX];
    let mut request = |words: Words, data: &[u8]| {
        let (w, len) = server.borrow_mut().serve(1, words, data, 0, &mut reply);
        out[..len].copy_from_slice(&reply[..len]);
        (w, out[..len].to_vec())
    };
    // Ouvrir en création à l'heure 0 (inconnue), puis métadonnées datées.
    let (w, _) = request([1, 1 | 16, 0, 0], b"sans-heure");
    assert_eq!(w[0], 0);
    let (w, _) = request([7, 0, 1, 0], b"sans-heure");
    assert_eq!(w[0], 0);
    assert_eq!((w[2], w[3]), (0, 0), "dates inconnues, jamais inventées");
}

#[test]
fn space_tells_the_volume_and_the_account() {
    let server = world();
    let mut c = client(&server, 1);
    let before = c.space().unwrap();
    assert_eq!(before.total, 1024 * 4096);
    assert!(before.free > 0 && before.free < before.total);
    // Sans table : pas de quota.
    assert_eq!((before.limit, before.objects_limit), (u64::MAX, u64::MAX));
    assert_eq!(before.available(), before.free);
    let len = scaled(200_000);
    put(&mut c, b"gros.bin", &pattern(len, 1));
    c.sync().unwrap();
    let after = c.space().unwrap();
    assert!(
        before.free - after.free >= len as u64,
        "{before:?} → {after:?}"
    );
}

#[test]
fn space_counts_the_quota_of_a_private_account() {
    let server = volume(&[("home/", b"")], 2048, WriteOptions::default());
    {
        let table = parse_table(b"9:bureau:partage:1M/64;14:reseau:prive:256K/16").unwrap();
        let mut s = server.borrow_mut();
        for admission in &table {
            s.admit(admission, 5).unwrap();
        }
        for accounted in s.account(&table, 5) {
            accounted.result.unwrap();
        }
        s.commit().unwrap();
    }
    let mut c = client(&server, 14);
    let space = c.space().unwrap();
    assert_eq!((space.limit, space.objects_limit), (256 << 10, 16));
    put(&mut c, b"a.bin", &pattern(40_000, 2));
    let space = c.space().unwrap();
    // Nœud et dix blocs de données, au bloc de 4 Kio.
    assert!(space.used >= 11 * 4096, "{space:?}");
    assert_eq!(space.available(), space.limit - space.used);
    assert!(space.objects >= 1);
}

#[test]
fn a_staged_file_stays_hidden_until_installed() {
    let server = world();
    let mut c = client(&server, 1);
    let data = pattern(scaled(300_000), 3);
    let half = data.len() / 2;
    let staged = c.stage(b"docs/gros.bin").unwrap();
    assert_eq!(staged.path(), b"docs/gros.bin");
    // Par tranches, à des décalages quelconques : la fin d'abord.
    c.write(staged.handle, half as u64, &data[half..]).unwrap();
    c.write(staged.handle, 0, &data[..half]).unwrap();
    // Ni sous son nom final, ni dans la liste.
    refused(c.stat_path(b"docs/gros.bin"), Status::NotFound);
    assert_eq!(names(&mut c, b"docs"), ["a.txt"]);
    c.install(&staged, false).unwrap();
    assert_eq!(names(&mut c, b"docs"), ["a.txt", "gros.bin"]);
    assert_eq!(content(&mut c, b"docs/gros.bin"), data);

    // Un nom pris : refusé sans rien changer, puis abandonné.
    let again = c.stage(b"docs/gros.bin").unwrap();
    c.write(again.handle, 0, b"autre").unwrap();
    refused(c.install(&again, false), Status::Exists);
    assert_eq!(content(&mut c, b"docs/gros.bin"), data);
    c.abandon(again);
    assert_eq!(names(&mut c, b"docs"), ["a.txt", "gros.bin"]);
    refused(c.stat_path(b"docs/gros.bin.~sfs"), Status::NotFound);
    // Remplacer, quand on le demande.
    let third = c.stage(b"docs/gros.bin").unwrap();
    c.write(third.handle, 0, b"court").unwrap();
    c.install(&third, true).unwrap();
    assert_eq!(content(&mut c, b"docs/gros.bin"), b"court");
}

#[test]
fn a_staged_file_left_by_a_dead_writer_is_swept_and_its_space_returned() {
    let server = world();
    {
        let mut c = client(&server, 1);
        let staged = c.stage(b"docs/mort.bin").unwrap();
        c.write(staged.handle, 0, &pattern(scaled(100_000), 4))
            .unwrap();
        c.sync().unwrap();
        // Le client meurt sans installer ni abandonner : sa poignée reste
        // tenue jusqu'à la relance du service.
        let _ = staged;
    }
    let writer = Rc::try_unwrap(server)
        .ok()
        .unwrap()
        .into_inner()
        .into_volume()
        .into_writer();
    let device = writer.into_device();
    let writer = FsWriter::mount(device, WriteOptions::default()).unwrap();
    let server = Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(writer))));
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    let before = c.space().unwrap();
    // Plus personne ne le tient : le listage le retire.
    assert_eq!(names(&mut c, b"docs"), ["a.txt"]);
    refused(c.stat_path(b"docs/mort.bin.~sfs"), Status::NotFound);
    c.sync().unwrap();
    let after = c.space().unwrap();
    assert!(
        after.free >= before.free + scaled(100_000) as u64,
        "{before:?} → {after:?}"
    );
}

#[test]
fn a_server_side_copy_is_a_thousand_times_fewer_messages() {
    // 16 Mio : la source et sa copie, 3 Mio chacune. Sous Miri, des pas
    // de 64 Kio au lieu de 1 Mio : la même suite (trois tranches et la
    // fin), 16 fois moins d'octets.
    let step = if cfg!(miri) { 64 << 10 } else { COPY_MAX };
    let server = volume(SPEC, 4096, WriteOptions::default());
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    let data = pattern(3 * step as usize, 5);
    let staged = c.stage(b"source.bin").unwrap();
    c.write(staged.handle, 0, &data).unwrap();
    c.install(&staged, false).unwrap();

    let (mut c, calls) = counting(&server, 1);
    let from = c.open(b"source.bin", OpenFlags::READ).unwrap().handle;
    let staged = c.stage(b"copie.bin").unwrap();
    let start = *calls.borrow();
    let mut offset = 0u64;
    let mut progress = Vec::new();
    loop {
        let n = c
            .copy_range(from, offset, staged.handle, offset, step)
            .unwrap();
        if n == 0 {
            break;
        }
        offset += u64::from(n);
        progress.push(offset);
    }
    let copy_calls = *calls.borrow() - start;
    c.install(&staged, false).unwrap();
    c.close(from).unwrap();
    assert_eq!(offset, data.len() as u64);
    assert_eq!(progress.len(), 3, "une tranche par pas : {progress:?}");
    // Trois tranches et la fin, contre 2 × 12 288 messages en passant par
    // le client (1 000 fois plus ; 2 × 768 sous Miri, 300 fois plus).
    assert_eq!(copy_calls, 4);
    let through_client = 2 * data.len().div_ceil(DATA_MAX) as u64;
    let fewer = if cfg!(miri) { 300 } else { 1000 };
    assert!(through_client >= fewer * copy_calls);
    let mut c = client(&server, 1);
    assert_eq!(content(&mut c, b"copie.bin"), data);
}

#[test]
fn a_copy_is_checked_like_a_read_and_a_write() {
    let server = world();
    let mut c = client(&server, 1);
    put(&mut c, b"f.bin", &pattern(10_000, 6));
    let read = c.open(b"f.bin", OpenFlags::READ).unwrap().handle;
    let write = c.open(b"g.bin", NEW).unwrap().handle;
    let dir = c.open(b"docs", OpenFlags::DIRECTORY).unwrap().handle;
    // Destination ouverte en lecture : refusée.
    refused(c.copy_range(write, 0, read, 0, 10), Status::Denied);
    // Un dossier n'est ni source ni destination.
    refused(c.copy_range(dir, 0, write, 0, 10), Status::NotAFile);
    // Même fichier, plages qui se chevauchent : refusé ; disjointes : faite.
    let same = c.open(b"f.bin", RW).unwrap().handle;
    refused(c.copy_range(same, 0, same, 100, 200), Status::BadRequest);
    assert_eq!(c.copy_range(same, 0, same, 10_000, 200), Ok(200));
    // Sur lui-même, plus loin : jamais plus que la source n'avait au
    // départ (10 200 octets), quoiqu'elle grandisse en route.
    assert_eq!(c.copy_range(same, 0, same, 20_000, 15_000), Ok(10_200));
    assert_eq!(c.stat(same).unwrap().size, 30_200);
    // Source finie : ce qui reste, puis 0.
    assert_eq!(c.copy_range(read, 30_100, write, 0, 1000), Ok(100));
    assert_eq!(c.copy_range(read, 30_200, write, 0, 1000), Ok(0));
    // Poignée d'un autre client.
    let mut other = client(&server, 2);
    refused(other.copy_range(read, 0, write, 0, 10), Status::BadHandle);
    // Le lecteur seul (appelant 3) ne copie pas vers ce qu'il ne peut
    // ouvrir en écriture.
    let mut reader = client(&server, 3);
    refused(reader.open(b"h.bin", NEW), Status::Denied);
    let meta = c.stat(write).unwrap();
    assert_eq!((meta.kind, meta.size), (Kind::File, 100));
}

#[test]
fn a_copy_that_runs_out_of_space_stops_short_then_refuses() {
    // Une source des trois cinquièmes de ce que le client peut écrire :
    // elle tient une fois, pas deux. 1 Mio de volume ; 256 Kio sous Miri.
    let blocks = if cfg!(miri) { 64 } else { 256 };
    let server = volume(&[("home/", b"")], blocks, WriteOptions::default());
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = client(&server, 1);
    let len = usize::try_from(c.space().unwrap().available() * 3 / 5).unwrap();
    assert!(len > 3072, "{len}");
    put(&mut c, b"s.bin", &pattern(len, 7));
    c.sync().unwrap();
    let from = c.open(b"s.bin", OpenFlags::READ).unwrap().handle;
    let staged = c.stage(b"d.bin").unwrap();
    let mut offset = 0u64;
    let status = loop {
        match c.copy_range(from, offset, staged.handle, offset, COPY_MAX) {
            Ok(0) => panic!("la copie a tenu ({offset} octets)"),
            Ok(n) => offset += u64::from(n),
            Err(ardoise_proto::Error::Refused(status)) => break status,
            Err(e) => panic!("{e:?}"),
        }
    };
    assert!(
        matches!(status, Status::NoSpace | Status::QuotaExceeded),
        "{status:?}"
    );
    assert!(offset < len as u64);
    // Rien d'à moitié écrit sous le nom final.
    refused(c.stat_path(b"d.bin"), Status::NotFound);
    c.abandon(staged);
    assert_eq!(names(&mut c, b""), ["s.bin"]);
}
