//! L'adaptateur contre un faux service qui parle le vrai format de fil : les
//! demandes passent par `quartz_wire::block::Server`, exactement comme chez
//! le relais de lecture seule de Quartz (ou, construit inscriptible, chez
//! un pilote). Chaque message émis est consigné.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    missing_docs
)]

mod common;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use ardoise_blocs::{OpenError, ReadDisk};
use ardoise_core::{BlockDevice, Budget, IoError};
use ardoise_disk::{Area, Sectors, linux_area};
use ardoise_ext4::{Ext4, FileType, ROOT_INODE};
use common::{HANDLE, Mem, Pilot, Restarting, ops, pattern, pilot};
use quartz_wire::Words;
use quartz_wire::block::{
    Error, LABEL, Link, OP_ATTACH, OP_DETACH, OP_FLUSH, OP_INFO, OP_READ, OP_WRITE,
    STATUS_NO_WINDOW, status,
};

#[test]
fn a_read_is_cut_to_the_window_and_says_exactly_what_it_asks() {
    let bytes = pattern(256 * 512);
    // Fenêtre d'une page : huit secteurs par transfert.
    let (link, window, seen) = pilot(bytes.clone(), 512, false, 4096);
    let disk = ReadDisk::open(link, window).unwrap();
    assert_eq!((disk.sector_bytes(), disk.sectors()), (512, 256));
    assert_eq!(
        seen.borrow().sent,
        [[OP_INFO, 0, 0, 0], [OP_ATTACH, 0, 0, 0]]
    );

    let mut buf = vec![0u8; 19 * 512];
    disk.read(5, &mut buf).unwrap();
    assert!(buf == bytes[5 * 512..24 * 512]);
    assert_eq!(
        seen.borrow().sent[2..],
        [[OP_READ, 5, 8, 0], [OP_READ, 13, 8, 0], [OP_READ, 21, 3, 0]]
    );
    // Le dernier secteur du disque, puis ce qui en sort : refusé, et le
    // refus vient du client du protocole, sans message.
    let mut one = [0u8; 512];
    disk.read(255, &mut one).unwrap();
    assert!(one == bytes[255 * 512..]);
    let sent = seen.borrow().sent.len();
    assert_eq!(disk.read(256, &mut one), Err(IoError));
    assert_eq!(disk.read(u64::MAX, &mut one), Err(IoError));
    assert_eq!(disk.read(250, &mut vec![0u8; 8 * 512]), Err(IoError));
    // Un transfert qui n'est pas en secteurs entiers, ou vide.
    assert_eq!(disk.read(0, &mut [0u8; 100]), Err(IoError));
    assert_eq!(disk.read(0, &mut []), Err(IoError));
    assert_eq!(seen.borrow().sent.len(), sent);

    // Rendre la fenêtre : une demande, la dernière.
    let (mut link, _window) = disk.close();
    assert_eq!(seen.borrow().sent.last(), Some(&[OP_DETACH, 0, 0, 0]));
    // Le pilote ne la tient plus : une lecture directe n'a plus de fenêtre.
    assert_eq!(link.call(LABEL, [OP_READ, 0, 1, 0], None), Ok(status(3)));

    // Secteurs de 4 096 octets, fenêtre de deux pages.
    let (link, window, seen) = pilot(bytes.clone(), 4096, false, 8192);
    let disk = ReadDisk::open(link, window).unwrap();
    assert_eq!((disk.sector_bytes(), disk.sectors()), (4096, 32));
    let mut buf = vec![0u8; 3 * 4096];
    disk.read(29, &mut buf).unwrap();
    assert!(buf == bytes[29 * 4096..]);
    assert_eq!(
        seen.borrow().sent[2..],
        [[OP_READ, 29, 2, 0], [OP_READ, 31, 1, 0]]
    );
}

#[test]
fn a_pilot_that_refuses_or_lies_is_an_error_never_a_panic() {
    let bytes = pattern(64 * 512);
    // Géométrie impossible, état inconnu, forme d'une autre réponse.
    for lie in [
        [0, 512, 0, 0],
        [0, 300, 64, 0],
        [9, 0, 0, 0],
        [0, 512, 64, 1],
    ] {
        let (mut link, window, _) = pilot(bytes.clone(), 512, false, 4096);
        link.lie = Some(lie);
        assert!(
            matches!(
                ReadDisk::open(link, window),
                Err(OpenError::Describe(Error::Malformed | Error::Refused(9)))
            ),
            "{lie:?}"
        );
    }
    // Fenêtre refusée par le pilote : rien n'est ouvert.
    let (link, window, seen) = pilot(bytes.clone(), 512, false, 4096);
    let wrong = Mem(HANDLE + 1, Rc::clone(&window.1));
    assert!(matches!(
        ReadDisk::open(link, wrong).err(),
        Some(OpenError::Attach(Error::Refused(1)))
    ));
    assert_eq!(ops(&seen), [OP_INFO, OP_ATTACH]);
    // Fenêtre qui ne loge pas un secteur : refusée avant de la confier.
    let (link, window, seen) = pilot(vec![0u8; 8 * 4096], 4096, false, 4096);
    window.1.borrow_mut().truncate(2048);
    assert!(matches!(
        ReadDisk::open(link, window).err(),
        Some(OpenError::Window)
    ));
    assert_eq!(ops(&seen), [OP_INFO]);
    // Une lecture à laquelle le pilote répond n'importe quoi, ou refuse.
    for lie in [[0, 1, 0, 0], [5, 0, 0, 0], [77, 0, 0, 0]] {
        let (link, window, _) = pilot(bytes.clone(), 512, false, 4096);
        // Appels : décrire (0), confier (1), puis la première lecture (2).
        let liar = Liar {
            inner: link,
            at: 2,
            lie,
        };
        let disk = ReadDisk::open(liar, window).unwrap();
        let mut buf = [0u8; 512];
        assert_eq!(disk.read(0, &mut buf), Err(IoError), "{lie:?}");
        // La suivante est servie : l'erreur n'a rien cassé.
        disk.read(1, &mut buf).unwrap();
        assert!(buf == bytes[512..1024]);
    }
}

/// Un point d'appel dont la réponse au `at`-ième appel est `lie`.
struct Liar<L> {
    inner: L,
    at: u32,
    lie: Words,
}

impl<L: Link<Error = ()>> Link for Liar<L> {
    type Error = ();

    fn call(&mut self, label: u32, words: Words, window: Option<u64>) -> Result<Words, ()> {
        let honest = self.inner.call(label, words, window)?;
        let lying = self.at == 0;
        self.at = self.at.wrapping_sub(1);
        Ok(if lying { self.lie } else { honest })
    }
}

fn images() -> PathBuf {
    static MADE: std::sync::Once = std::sync::Once::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("target/ext4-images");
    MADE.call_once(|| {
        if !dir.join("pret").exists() {
            let made = std::process::Command::new(root.join("scripts/images-ext4.sh"))
                .arg(&dir)
                .output()
                .expect("scripts/images-ext4.sh (e2fsprogs, python3) est nécessaire à cet essai");
            assert!(made.status.success());
        }
    });
    dir
}

/// Parcourt tout ce qui se lit d'un volume ext4 ; les erreurs sont
/// permises (volume abîmé), pas les paniques. Rend le nombre d'objets vus.
fn walk<D: BlockDevice>(fs: &Ext4<D>, ino: u32, depth: u32, budget: &mut Budget) -> u32 {
    let Ok(inode) = fs.inode(ino, budget) else {
        return 0;
    };
    let mut seen = 1;
    match inode.kind {
        FileType::Directory if depth < 4 => {
            let mut children = Vec::new();
            let _ = fs.for_each(&inode, budget, &mut |entry| {
                children.push(entry.ino);
                children.len() < 64
            });
            for child in children {
                seen += walk(fs, child, depth + 1, budget);
            }
        }
        FileType::Regular => {
            let mut buf = [0u8; 8192];
            let mut at = 0;
            while at < inode.size.min(1 << 18) {
                match fs.read_at(&inode, at, &mut buf, budget) {
                    Ok(n) if n > 0 => at += n as u64,
                    _ => break,
                }
            }
        }
        FileType::Symlink => {
            let _ = fs.read_link(&inode, &mut [0u8; 4096], budget);
        }
        _ => {}
    }
    seen
}

/// Tout ce que `ext4d` fait d'un disque : chercher la partition, monter,
/// parcourir. Rend le nombre d'objets vus.
fn explore(disk: &ReadDisk<Pilot, Mem>, partitioned: bool) -> u32 {
    let area = if partitioned {
        match linux_area(disk, None) {
            Ok(area) => area,
            Err(_) => return 0,
        }
    } else {
        Area::whole(disk).unwrap()
    };
    let bytes = area.bytes();
    let Ok(fs) = Ext4::mount(area, 0, bytes) else {
        return 0;
    };
    walk(&fs, ROOT_INODE, 0, &mut Budget::new(200_000))
}

#[test]
fn reading_ext4_never_emits_a_write_whatever_the_volume() {
    let dir = images();
    let mut volumes = 0;
    let mut objects = 0;
    for (name, partitioned) in [
        ("disque/disque.img", true),
        ("disque/disque-journal.img", true),
        ("disque/disque-nu.img", true),
        ("disque/disque-superbloc.img", true),
        ("disque/disque-inodes.img", true),
        ("defaut.img", false),
        ("petit.img", false),
        ("sanssomme.img", false),
        ("enligne.img", false),
        ("sansjournal.img", false),
        ("enligne-nue.img", false),
    ] {
        let good = std::fs::read(dir.join(name)).unwrap();
        // Le volume tel quel, puis abîmé de dix façons : métadonnées du
        // début retournées, zones mises à zéro ou à un.
        let mut variants = vec![good.clone()];
        let start = if partitioned { 1 << 20 } else { 0 };
        for k in 0..10usize {
            let mut bad = good.clone();
            let at = start + 1024 + k * 997 * 4;
            match k % 3 {
                0 => bad[at] ^= 0x5A,
                1 => bad[at..at + 64].fill(0),
                _ => bad[at..at + 300].fill(0xFF),
            }
            variants.push(bad);
        }
        for (k, bytes) in variants.into_iter().enumerate() {
            // Deux fois : devant un service en lecture seule, puis devant
            // un pilote qui laisserait écrire — le pire cas.
            for writable in [false, true] {
                let (link, window, seen) = pilot(bytes.clone(), 512, writable, 65536);
                let disk = ReadDisk::open(link, window).unwrap();
                objects += explore(&disk, partitioned);
                let _ = disk.close();
                let seen = seen.borrow();
                for words in &seen.sent {
                    assert!(
                        matches!(words[0], OP_INFO | OP_ATTACH | OP_READ | OP_DETACH),
                        "{name} n° {k} : message {words:?}"
                    );
                    assert!(words[0] != OP_WRITE && words[0] != OP_FLUSH);
                }
                assert!(seen.sent.len() > 2, "{name} n° {k}");
                assert_eq!(seen.flushes, 0);
                assert!(seen.disk == bytes, "{name} n° {k}");
                volumes += 1;
            }
        }
    }
    assert_eq!(volumes, 11 * 11 * 2);
    // Les volumes sains ont bien été parcourus, pas seulement refusés.
    assert!(objects > 2000, "{objects} objets");
}

#[test]
fn a_service_that_forgot_the_window_gets_it_again_once() {
    let bytes = pattern(64 * 512);
    let (link, window, seen) = pilot(bytes.clone(), 512, false, 4096);
    let disk = ReadDisk::open(Restarting { inner: link, at: 3 }, window).unwrap();
    let mut buf = [0u8; 1024];
    disk.read(2, &mut buf).unwrap();
    // Le service meurt et revient avant la lecture suivante : elle est
    // refusée faute de fenêtre, la fenêtre est confiée de nouveau, la
    // lecture rejouée. L'appelant n'en voit rien.
    disk.read(7, &mut buf).unwrap();
    assert!(buf == bytes[7 * 512..9 * 512]);
    assert_eq!(
        seen.borrow().sent[2..],
        [
            [OP_READ, 2, 2, 0],
            [OP_READ, 7, 2, 0],
            [OP_ATTACH, 0, 0, 0],
            [OP_READ, 7, 2, 0]
        ]
    );
    disk.read(9, &mut buf).unwrap();
    assert_eq!(seen.borrow().sent.len(), 7);

    // Un service qui dit toujours n'avoir pas de fenêtre : une reprise,
    // pas deux, puis l'erreur.
    let (link, window, seen) = pilot(bytes.clone(), 512, false, 4096);
    let disk = ReadDisk::open(Amnesic(link), window).unwrap();
    assert_eq!(disk.read(0, &mut buf), Err(IoError));
    assert_eq!(
        ops(&seen),
        [OP_INFO, OP_ATTACH, OP_READ, OP_ATTACH, OP_READ]
    );
    // Un service qui refuse la fenêtre à la reprise : l'erreur, sans
    // seconde lecture.
    let (link, window, seen) = pilot(bytes, 512, false, 4096);
    let liar = Liar {
        inner: Restarting { inner: link, at: 2 },
        at: 3,
        lie: status(1),
    };
    let disk = ReadDisk::open(liar, window).unwrap();
    assert_eq!(disk.read(0, &mut buf), Err(IoError));
    assert_eq!(ops(&seen), [OP_INFO, OP_ATTACH, OP_READ, OP_ATTACH]);
}

/// Un service qui prend la fenêtre et répond à toute lecture qu'il n'en a
/// pas.
struct Amnesic(Pilot);

impl Link for Amnesic {
    type Error = ();

    fn call(&mut self, label: u32, words: Words, window: Option<u64>) -> Result<Words, ()> {
        let reply = self.0.call(label, words, window)?;
        Ok(if words[0] == OP_READ {
            status(STATUS_NO_WINDOW)
        } else {
            reply
        })
    }
}
