//! Table GPT fabriquée par `sfdisk` sur l'hôte (dans un fichier, sans
//! droits), relue ; puis chaque champ abîmé.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::io::Write;
use std::process::{Command, Stdio};

use ardoise_core::MemDevice;
use ardoise_gpt::{GptError, LINUX_FILESYSTEM, crc32, read};

const DISK: usize = 8 << 20;

/// Disque de 8 Mio à deux partitions, fait par `sfdisk`.
fn disk() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "gpt-{}-{:?}.img",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, vec![0u8; DISK]).unwrap();
    let mut tool = Command::new("sfdisk")
        .arg("--quiet")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("sfdisk (util-linux) est nécessaire à cet essai");
    tool.stdin
        .take()
        .unwrap()
        .write_all(
            b"label: gpt\n\
              start=2048, size=4096, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=silex\n\
              start=8192, size=2048, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=esp\n",
        )
        .unwrap();
    assert!(tool.wait().unwrap().success());
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(bytes.len(), DISK);
    bytes
}

fn parse(bytes: &[u8]) -> Result<Vec<ardoise_gpt::Partition>, GptError> {
    read(&MemDevice::from_bytes(bytes))
}

/// Recalcule la somme de l'en-tête après une modification voulue.
fn reseal(disk: &mut [u8]) {
    // Bornée : l'essai de mutations abîme aussi ce champ.
    let size = (u32::from_le_bytes(disk[512 + 12..512 + 16].try_into().unwrap()) as usize).min(512);
    disk[512 + 16..512 + 20].fill(0);
    let sum = crc32(&disk[512..512 + size]);
    disk[512 + 16..512 + 20].copy_from_slice(&sum.to_le_bytes());
}

fn name(partition: &ardoise_gpt::Partition) -> String {
    String::from_utf16(&partition.name)
        .unwrap()
        .trim_end_matches('\0')
        .to_string()
}

#[test]
fn the_sum_is_the_ieee_crc32() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
}

#[test]
fn a_table_made_by_sfdisk_is_read() {
    let parts = parse(&disk()).unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].index, 0);
    assert_eq!(parts[0].type_guid, LINUX_FILESYSTEM);
    assert_eq!(
        (parts[0].first_byte, parts[0].bytes),
        (2048 * 512, 4096 * 512)
    );
    assert_eq!(name(&parts[0]), "silex");
    assert_eq!(parts[1].index, 1);
    assert_eq!(
        (parts[1].first_byte, parts[1].bytes),
        (8192 * 512, 2048 * 512)
    );
    assert_eq!(name(&parts[1]), "esp");
    assert_ne!(parts[0].guid, parts[1].guid);
    assert_ne!(parts[1].type_guid, LINUX_FILESYSTEM);
}

#[test]
fn a_disk_without_table_says_so() {
    assert_eq!(parse(&vec![0u8; DISK]), Err(GptError::NoTable));
    let mut d = disk();
    d[512] ^= 1;
    assert_eq!(parse(&d), Err(GptError::NoTable));
    // Trop petit pour porter un secteur 1.
    assert_eq!(read(&MemDevice::new(0)), Err(GptError::Io));
}

#[test]
fn every_field_of_the_header_is_checked() {
    let good = disk();
    // Un octet de l'en-tête change : la somme le voit.
    for at in [8usize, 20, 40, 56, 72, 80, 84, 88, 91] {
        let mut d = good.clone();
        d[512 + at] ^= 0x10;
        assert_eq!(parse(&d), Err(GptError::BadHeader), "octet {at}");
    }
    // Les mêmes champs, somme refaite : chaque borne refuse.
    let sealed = |at: usize, value: &[u8]| {
        let mut d = good.clone();
        d[512 + at..512 + at + value.len()].copy_from_slice(value);
        reseal(&mut d);
        parse(&d)
    };
    assert_eq!(sealed(12, &91u32.to_le_bytes()), Err(GptError::BadHeader));
    assert_eq!(sealed(12, &513u32.to_le_bytes()), Err(GptError::BadHeader));
    assert_eq!(sealed(24, &2u64.to_le_bytes()), Err(GptError::BadHeader));
    assert_eq!(sealed(80, &129u32.to_le_bytes()), Err(GptError::BadEntries));
    assert_eq!(sealed(84, &127u32.to_le_bytes()), Err(GptError::BadEntries));
    assert_eq!(sealed(84, &132u32.to_le_bytes()), Err(GptError::BadEntries));
    assert_eq!(sealed(84, &520u32.to_le_bytes()), Err(GptError::BadEntries));
    assert_eq!(sealed(72, &1u64.to_le_bytes()), Err(GptError::BadEntries));
    assert_eq!(
        sealed(72, &u64::MAX.to_le_bytes()),
        Err(GptError::BadEntries)
    );
    assert_eq!(
        sealed(72, &((DISK as u64) / 512 - 1).to_le_bytes()),
        Err(GptError::BadEntries)
    );
    // Moins d'entrées annoncées : la somme du tableau ne tient plus.
    assert_eq!(sealed(80, &64u32.to_le_bytes()), Err(GptError::BadEntries));
    // Un en-tête plus long que 92 octets reste lisible si sa somme suit.
    let mut d = good.clone();
    d[512 + 12..512 + 16].copy_from_slice(&96u32.to_le_bytes());
    reseal(&mut d);
    assert_eq!(parse(&d).unwrap().len(), 2);
}

#[test]
fn every_entry_is_checked() {
    let good = disk();
    let table = 2 * 512;
    let mut d = good.clone();
    d[table + 56] ^= 1;
    assert_eq!(parse(&d), Err(GptError::BadEntries));
    // Entrée modifiée, sommes refaites.
    let sealed = |at: usize, value: u64| {
        let mut d = good.clone();
        d[table + at..table + at + 8].copy_from_slice(&value.to_le_bytes());
        let sum = crc32(&d[table..table + 128 * 128]);
        d[512 + 88..512 + 92].copy_from_slice(&sum.to_le_bytes());
        reseal(&mut d);
        parse(&d)
    };
    let sectors = (DISK / 512) as u64;
    assert_eq!(sealed(40, sectors), Err(GptError::BadPartition));
    assert_eq!(sealed(40, 2047), Err(GptError::BadPartition));
    assert_eq!(sealed(40, u64::MAX), Err(GptError::BadPartition));
    assert_eq!(sealed(32, 1), Err(GptError::BadPartition));
    assert_eq!(sealed(32, u64::MAX), Err(GptError::BadPartition));
    // À la borne : le dernier secteur du disque, et une partition d'un secteur.
    let last = sealed(40, sectors - 1).unwrap();
    assert_eq!(last[0].first_byte + last[0].bytes, DISK as u64);
    assert_eq!(sealed(40, 2048).unwrap()[0].bytes, 512);
    // Type nul : l'entrée est vide, quoi qu'elle porte.
    let mut d = good.clone();
    d[table..table + 16].fill(0);
    let sum = crc32(&d[table..table + 128 * 128]);
    d[512 + 88..512 + 92].copy_from_slice(&sum.to_le_bytes());
    reseal(&mut d);
    let parts = parse(&d).unwrap();
    assert_eq!((parts.len(), parts[0].index), (1, 1));
}

#[test]
fn a_mangled_table_never_panics_nor_leaves_the_disk() {
    let good = disk();
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut read_ok = 0;
    for _ in 0..3000 {
        let mut d = good.clone();
        for _ in 0..1 + next() % 3 {
            // En-tête et début du tableau.
            let at = 512 + (next() % 1024) as usize;
            d[at] = next() as u8;
        }
        if next() % 2 == 0 {
            let sum = crc32(&d[1024..1024 + 128 * 128]);
            d[512 + 88..512 + 92].copy_from_slice(&sum.to_le_bytes());
            reseal(&mut d);
        }
        if let Ok(parts) = parse(&d) {
            read_ok += 1;
            for p in parts {
                assert!(p.bytes > 0 && p.first_byte + p.bytes <= DISK as u64);
            }
        }
    }
    assert!(read_ok > 100, "{read_ok} tables relues seulement");
}

/// Change des champs de l'en-tête, puis refait la somme du tableau tel
/// que l'en-tête le décrit maintenant, et celle de l'en-tête : seules les
/// bornes peuvent encore refuser.
fn consistent(good: &[u8], fields: &[(usize, u64, usize)]) -> Vec<u8> {
    let mut d = good.to_vec();
    for &(at, value, len) in fields {
        d[512 + at..512 + at + len].copy_from_slice(&value.to_le_bytes()[..len]);
    }
    let field = |at: usize| u32::from_le_bytes(d[512 + at..512 + at + 4].try_into().unwrap());
    let first = u64::from_le_bytes(d[512 + 72..512 + 80].try_into().unwrap()) as usize;
    let bytes = field(80) as usize * field(84) as usize;
    let sum = crc32(&d[first * 512..first * 512 + bytes]);
    d[512 + 88..512 + 92].copy_from_slice(&sum.to_le_bytes());
    reseal(&mut d);
    d
}

#[test]
fn the_bounds_refuse_even_when_every_sum_agrees() {
    let good = disk();
    // Une entrée de trop, une taille d'entrée qui n'est pas un multiple de
    // 8, hors bornes : refusées par leur borne, pas par une somme.
    assert_eq!(
        parse(&consistent(&good, &[(80, 129, 4)])),
        Err(GptError::BadEntries)
    );
    assert_eq!(
        parse(&consistent(&good, &[(84, 132, 4)])),
        Err(GptError::BadEntries)
    );
    assert_eq!(
        parse(&consistent(&good, &[(84, 520, 4)])),
        Err(GptError::BadEntries)
    );
    assert_eq!(
        parse(&consistent(&good, &[(84, 120, 4), (80, 8, 4)])),
        Err(GptError::BadEntries)
    );
    // Un tableau qui commencerait sur l'en-tête.
    assert_eq!(
        parse(&consistent(&good, &[(72, 1, 8)])),
        Err(GptError::BadEntries)
    );
    // À la borne : 128 entrées de 128 octets, déplacées pour finir au
    // dernier octet du disque, sont lues.
    let last = (DISK / 512 - 32) as u64;
    let mut moved = good.clone();
    let table = moved[1024..1024 + 128 * 128].to_vec();
    moved[last as usize * 512..].copy_from_slice(&table);
    assert_eq!(
        parse(&consistent(&moved, &[(72, last, 8)])).unwrap().len(),
        2
    );
}

#[test]
fn a_partition_may_start_at_the_second_sector() {
    let good = disk();
    let mut d = good.clone();
    d[1024 + 32..1024 + 40].copy_from_slice(&2u64.to_le_bytes());
    let parts = parse(&consistent(&d, &[])).unwrap();
    assert_eq!(parts[0].first_byte, 1024);
}
