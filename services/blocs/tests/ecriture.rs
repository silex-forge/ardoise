//! Écrire par le protocole des blocs : `WriteDisk`, le disque d'`ardoised`
//! sur la partition que le relais d'écriture de Quartz lui confie, contre
//! le faux service des essais.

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

use std::collections::BTreeMap;

use ardoise_blocs::WriteDisk;
use ardoise_core::{Budget, Dir, Entry, IoError, WriteOptions};
use ardoise_disk::{ClaimError, DiskError, Fresh, Origin, Sectors, SectorsMut, claim, granted};
use common::{Restarting, ops, pattern, pilot};
use quartz_wire::block::{OP_ATTACH, OP_DETACH, OP_FLUSH, OP_INFO, OP_READ, OP_WRITE};

#[test]
fn a_write_is_cut_to_the_window_and_lands_where_asked() {
    let bytes = pattern(256 * 512);
    // Fenêtre d'une page : huit secteurs par transfert.
    let (link, window, seen) = pilot(bytes.clone(), 512, true, 4096);
    let mut disk = WriteDisk::open(link, window).unwrap();
    assert!(disk.writable() && disk.durable());
    assert_eq!((disk.sector_bytes(), disk.sectors()), (512, 256));

    let data: Vec<u8> = (0..19 * 512usize).map(|i| (i % 253) as u8 ^ 0xA5).collect();
    disk.write(5, &data).unwrap();
    assert_eq!(
        seen.borrow().sent[2..],
        [
            [OP_WRITE, 5, 8, 0],
            [OP_WRITE, 13, 8, 0],
            [OP_WRITE, 21, 3, 0]
        ]
    );
    {
        let seen = seen.borrow();
        assert!(seen.disk[5 * 512..24 * 512] == data[..]);
        // Rien d'autre n'a bougé.
        assert!(seen.disk[..5 * 512] == bytes[..5 * 512]);
        assert!(seen.disk[24 * 512..] == bytes[24 * 512..]);
    }
    // Relu par le même disque.
    let mut back = vec![0u8; 19 * 512];
    disk.read(5, &mut back).unwrap();
    assert!(back == data);

    disk.flush().unwrap();
    assert_eq!(seen.borrow().flushes, 1);
    assert_eq!(*seen.borrow().sent.last().unwrap(), [OP_FLUSH, 0, 0, 0]);

    // Hors du disque, de travers ou vide : refusé sans un message.
    let sent = seen.borrow().sent.len();
    assert_eq!(disk.write(256, &[0u8; 512]), Err(IoError));
    assert_eq!(disk.write(u64::MAX, &[0u8; 512]), Err(IoError));
    assert_eq!(disk.write(250, &vec![0u8; 8 * 512]), Err(IoError));
    assert_eq!(disk.write(0, &[0u8; 100]), Err(IoError));
    assert_eq!(disk.write(0, &[]), Err(IoError));
    assert_eq!(seen.borrow().sent.len(), sent);

    let _ = disk.close();
    assert_eq!(*seen.borrow().sent.last().unwrap(), [OP_DETACH, 0, 0, 0]);
}

#[test]
fn a_read_only_service_is_never_asked_to_write() {
    let bytes = pattern(64 * 512);
    let (link, window, seen) = pilot(bytes.clone(), 512, false, 4096);
    let mut disk = WriteDisk::open(link, window).unwrap();
    assert!(!disk.writable() && !disk.durable());
    assert_eq!(disk.write(0, &[1u8; 512]), Err(IoError));
    assert_eq!(disk.flush(), Err(IoError));
    assert_eq!(ops(&seen), [OP_INFO, OP_ATTACH]);
    // La partition n'est pas prise : rien n'est lu ni écrit pour cela.
    assert!(matches!(granted(disk), Err(DiskError::ReadOnly)));
    assert_eq!(ops(&seen), [OP_INFO, OP_ATTACH]);
    assert!(seen.borrow().disk == bytes);
}

#[test]
fn a_service_that_forgot_the_window_gets_it_again_once_for_a_write() {
    let bytes = pattern(64 * 512);
    let (link, window, seen) = pilot(bytes, 512, true, 4096);
    let mut disk = WriteDisk::open(Restarting { inner: link, at: 2 }, window).unwrap();
    // Le service meurt et revient avant l'écriture : refusée faute de
    // fenêtre, la fenêtre confiée de nouveau, l'écriture rejouée avec les
    // mêmes octets.
    let data = [0x42u8; 1024];
    disk.write(7, &data).unwrap();
    assert_eq!(
        seen.borrow().sent[2..],
        [
            [OP_WRITE, 7, 2, 0],
            [OP_ATTACH, 0, 0, 0],
            [OP_WRITE, 7, 2, 0]
        ]
    );
    assert!(seen.borrow().disk[7 * 512..9 * 512] == data);
}

fn welcome() -> Dir {
    let mut home = Dir::new();
    home.entries
        .insert(b"note.txt".to_vec(), Entry::File(b"bonjour".to_vec()));
    Dir {
        entries: BTreeMap::from([(b"home".to_vec(), Entry::Dir(home))]),
    }
}

const OPTIONS: WriteOptions = WriteOptions {
    allow_volatile: false,
    max_pending: 1 << 20,
};

#[test]
fn a_blank_partition_is_formatted_then_mounted_through_the_wire() {
    // Une partition neuve : des octets quelconques, aucune signature.
    let blank: Vec<u8> = (0..4096 * 512u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let root = welcome();
    let fresh = Fresh {
        root: &root,
        uuid: [9; 16],
        time: 1,
    };
    let (link, window, seen) = pilot(blank, 512, true, 65536);
    let disk = granted(WriteDisk::open(link, window).unwrap()).unwrap();
    let (writer, origin) = claim(disk, &fresh, OPTIONS).unwrap();
    assert_eq!(origin, Origin::Formatted);
    assert!(ops(&seen).contains(&OP_WRITE));
    assert!(seen.borrow().flushes > 0);
    let mut budget = Budget::new(1 << 20);
    let (id, _) = writer.resolve(b"home/note.txt", &mut budget).unwrap();
    let mut buf = [0u8; 16];
    assert_eq!(writer.read_at(id, 0, &mut buf, &mut budget).unwrap(), 7);
    let disk = writer.into_device().into_disk();
    let _ = disk.close();

    // Le même disque, de nouveau : monté, pas reformaté.
    let bytes = seen.borrow().disk.clone();
    let (link, window, seen) = pilot(bytes, 512, true, 65536);
    let disk = granted(WriteDisk::open(link, window).unwrap()).unwrap();
    let (_, origin) = claim(disk, &fresh, OPTIONS).unwrap();
    assert_eq!(origin, Origin::Mounted);
    assert!(!ops(&seen).contains(&OP_WRITE));
}

#[test]
fn a_foreign_partition_is_refused_without_a_write() {
    // La signature d'ext4 au bloc 0 de la partition (octet 1 080).
    let mut bytes = vec![0u8; 4096 * 512];
    bytes[1080..1082].copy_from_slice(&[0x53, 0xEF]);
    let root = welcome();
    let fresh = Fresh {
        root: &root,
        uuid: [9; 16],
        time: 1,
    };
    let (link, window, seen) = pilot(bytes.clone(), 512, true, 65536);
    let disk = granted(WriteDisk::open(link, window).unwrap()).unwrap();
    assert!(matches!(
        claim(disk, &fresh, OPTIONS),
        Err(ClaimError::Foreign(_))
    ));
    for op in ops(&seen) {
        assert!(matches!(op, OP_INFO | OP_ATTACH | OP_READ), "message {op}");
    }
    assert_eq!(seen.borrow().flushes, 0);
    assert!(seen.borrow().disk == bytes);
}
