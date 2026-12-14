//! Table de partitions GPT, en lecture seule.
//!
//! [`read`] rend les partitions d'un disque : l'en-tête principal et le
//! tableau des entrées sont vérifiés par leurs sommes (CRC-32), chaque
//! champ est borné avant usage, et une partition qui sort du disque est
//! refusée. **Le disque est une entrée hostile** ; rien n'y est jamais
//! écrit.
//!
//! Limites dites : secteurs de 512 octets seulement (ceux des disques et
//! clés courants ; un disque à secteurs de 4 096 octets est refusé
//! [`GptError::NoTable`]) ; l'en-tête de secours en fin de disque n'est
//! pas lu (un en-tête principal abîmé est une erreur, pas une réparation).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use ardoise_core::{BlockDevice, read_bytes};

/// Octets d'un secteur.
pub const SECTOR: u64 = 512;
/// Entrées lues, au plus (la norme en prévoit 128).
pub const MAX_ENTRIES: u32 = 128;
/// Taille d'une entrée, au plus.
pub const MAX_ENTRY_SIZE: u32 = 512;

/// Type « système de fichiers Linux » (0FC63DAF-8483-4772-8E79-3D69D8477DE4),
/// tel qu'il est rangé sur le disque.
pub const LINUX_FILESYSTEM: [u8; 16] = [
    0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4,
];

/// Refus de la lecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GptError {
    /// Le périphérique a échoué.
    Io,
    /// Pas de signature `EFI PART` au secteur 1.
    NoTable,
    /// En-tête incohérent ou de somme fausse.
    BadHeader,
    /// Tableau des entrées hors bornes, hors du disque ou de somme fausse.
    BadEntries,
    /// Une partition sort du disque ou finit avant de commencer.
    BadPartition,
}

/// Une partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    /// Rang dans la table, depuis 0.
    pub index: u32,
    /// Type, tel que rangé sur le disque.
    pub type_guid: [u8; 16],
    /// Identifiant unique, tel que rangé sur le disque.
    pub guid: [u8; 16],
    /// Premier octet sur le disque.
    pub first_byte: u64,
    /// Longueur en octets.
    pub bytes: u64,
    /// Nom (UTF-16, complété de zéros).
    pub name: [u16; 36],
}

/// CRC-32 (IEEE 802.3, celui de la GPT), bit à bit : les tables lues sont
/// petites.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = crc.wrapping_shr(1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

fn guid_at(bytes: &[u8], at: usize) -> Option<[u8; 16]> {
    let end = at.checked_add(16)?;
    bytes.get(at..end)?.try_into().ok()
}

/// Les partitions du disque `dev`, dans l'ordre de la table ; les entrées
/// vides sont sautées.
///
/// # Errors
/// Voir [`GptError`].
pub fn read<D: BlockDevice + ?Sized>(dev: &D) -> Result<Vec<Partition>, GptError> {
    let disk = dev
        .block_count()
        .checked_mul(4096)
        .ok_or(GptError::BadHeader)?;
    let mut header = [0u8; 512];
    read_bytes(dev, SECTOR, &mut header).map_err(|_| GptError::Io)?;
    if header.get(..8) != Some(b"EFI PART") {
        return Err(GptError::NoTable);
    }
    let field32 = |at| u32_at(&header, at).ok_or(GptError::BadHeader);
    let field64 = |at| u64_at(&header, at).ok_or(GptError::BadHeader);
    let size = usize::try_from(field32(12)?).map_err(|_| GptError::BadHeader)?;
    if !(92..=512).contains(&size) || field64(24)? != 1 {
        return Err(GptError::BadHeader);
    }
    let mut summed = header;
    summed.get_mut(16..20).ok_or(GptError::BadHeader)?.fill(0);
    if crc32(summed.get(..size).ok_or(GptError::BadHeader)?) != field32(16)? {
        return Err(GptError::BadHeader);
    }

    let (first, count, entry) = (field64(72)?, field32(80)?, field32(84)?);
    if count > MAX_ENTRIES || !(128..=MAX_ENTRY_SIZE).contains(&entry) || entry % 8 != 0 {
        return Err(GptError::BadEntries);
    }
    let bytes = u64::from(count).saturating_mul(u64::from(entry));
    let start = first.checked_mul(SECTOR).ok_or(GptError::BadEntries)?;
    if first < 2 || start.checked_add(bytes).is_none_or(|end| end > disk) {
        return Err(GptError::BadEntries);
    }
    let mut table = vec![0u8; usize::try_from(bytes).map_err(|_| GptError::BadEntries)?];
    read_bytes(dev, start, &mut table).map_err(|_| GptError::Io)?;
    if crc32(&table) != field32(88)? {
        return Err(GptError::BadEntries);
    }

    let mut partitions = Vec::new();
    let entry = usize::try_from(entry).map_err(|_| GptError::BadEntries)?;
    for (index, raw) in (0u32..).zip(table.chunks_exact(entry)) {
        let bad = GptError::BadPartition;
        let type_guid = guid_at(raw, 0).ok_or(bad)?;
        if type_guid == [0; 16] {
            continue;
        }
        let (first, last) = (u64_at(raw, 32).ok_or(bad)?, u64_at(raw, 40).ok_or(bad)?);
        let first_byte = first.checked_mul(SECTOR).ok_or(bad)?;
        let end = last
            .checked_add(1)
            .and_then(|sectors| sectors.checked_mul(SECTOR))
            .ok_or(bad)?;
        if first < 2 || end <= first_byte || end > disk {
            return Err(bad);
        }
        let mut name = [0u16; 36];
        for (unit, pair) in name
            .iter_mut()
            .zip(raw.get(56..128).ok_or(bad)?.chunks_exact(2))
        {
            *unit = u16::from_le_bytes(pair.try_into().map_err(|_| bad)?);
        }
        partitions.push(Partition {
            index,
            type_guid,
            guid: guid_at(raw, 16).ok_or(bad)?,
            first_byte,
            bytes: end.saturating_sub(first_byte),
            name,
        });
    }
    Ok(partitions)
}
