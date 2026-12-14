//! Lecteur ext4, **en lecture seule**, derrière le trait de blocs d'Ardoise.
//!
//! Pour ouvrir le disque d'un autre système (celui de l'utilisateur) sans
//! jamais y toucher : la crate ne demande qu'un [`BlockDevice`] (lecture
//! seule par son type), n'écrit rien, et **ne rejoue pas le journal** : un
//! volume qui en a besoin (`needs_recovery`, système pas démonté
//! proprement) est refusé ([`Error::NeedsRecovery`]). Le rejouer sur le
//! disque écrirait ; le rejouer en mémoire demande un second analyseur
//! (jbd2) face à une entrée hostile, qui n'est pas écrit : d'ici là, lire
//! un volume dont les métadonnées ne sont pas à jour serait mentir.
//!
//! Lu : superbloc, descripteurs de groupes (32 et 64 bits, `flex_bg`),
//! inodes, arbres d'étendues, dossiers linéaires et indexés (`htree`, lus
//! par leurs feuilles), liens symboliques, fichiers creux, données en
//! ligne (`inline_data`), sommes `metadata_csum` vérifiées (superbloc,
//! descripteurs, inodes, blocs d'étendues, feuilles de dossier).
//!
//! Refusé proprement ([`Error::Unsupported`]) : toute fonctionnalité
//! incompatible inconnue, `meta_bg`, chiffrement, compression, blocs de
//! plus de 4 Kio, fichiers à blocs indirects (ext2/ext3).
//!
//! **Le volume est une entrée hostile** : chaque champ est borné avant
//! usage, chaque descente suit des profondeurs strictement décroissantes,
//! chaque opération porte un [`Budget`] de blocs lus.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod data;
mod dir;

use alloc::vec;
use alloc::vec::Vec;

use ardoise_core::{BlockDevice, Budget, read_bytes};
use ardoise_format::crc32c::Crc32c;

pub use dir::DirEntry;

/// Inode du dossier racine.
pub const ROOT_INODE: u32 = 2;
/// Longueur d'un nom, au plus.
pub const NAME_MAX: usize = 255;

const MAGIC: u16 = 0xEF53;
const INCOMPAT_FILETYPE: u32 = 0x2;
const INCOMPAT_RECOVER: u32 = 0x4;
const INCOMPAT_EXTENTS: u32 = 0x40;
const INCOMPAT_64BIT: u32 = 0x80;
const INCOMPAT_FLEX_BG: u32 = 0x200;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const INCOMPAT_INLINE_DATA: u32 = 0x8000;
/// Fonctionnalités incompatibles que ce lecteur sait lire.
pub const INCOMPAT_SUPPORTED: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_RECOVER
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | INCOMPAT_FLEX_BG
    | INCOMPAT_CSUM_SEED
    | INCOMPAT_INLINE_DATA;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

pub(crate) const FLAG_INDEX: u32 = 0x1000;
pub(crate) const FLAG_ENCRYPT: u32 = 0x800;
pub(crate) const FLAG_EXTENTS: u32 = 0x8_0000;
pub(crate) const FLAG_INLINE: u32 = 0x1000_0000;

/// Ce que ce lecteur ne lit pas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// Fonctionnalités incompatibles inconnues (leurs bits).
    Features(u32),
    /// Blocs de plus de 4 Kio.
    BlockSize,
    /// Fichier à blocs indirects (ext2/ext3), sans arbre d'étendues.
    BlockMapped,
    /// Fichier ou dossier chiffré.
    Encrypted,
}

/// Erreur d'une opération.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Le périphérique a échoué.
    Io,
    /// Pas de superbloc ext4 à cet endroit.
    NotExt4,
    /// Volume lisible par un autre logiciel, pas par celui-ci.
    Unsupported(Unsupported),
    /// Le journal doit être rejoué : le volume n'a pas été démonté
    /// proprement. Refusé, jamais rejoué.
    NeedsRecovery,
    /// Une structure ne respecte pas le format (son nom).
    Corrupted(&'static str),
    /// Inode ou nom absent.
    NotFound,
    /// Un dossier était attendu.
    NotADirectory,
    /// Un fichier ordinaire était attendu.
    NotAFile,
    /// Un lien symbolique était attendu.
    NotALink,
    /// Budget de blocs lus épuisé.
    WorkLimit,
    /// Le tampon donné est trop petit.
    TooLarge,
}

/// Genre d'un inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    /// Fichier ordinaire.
    Regular,
    /// Dossier.
    Directory,
    /// Lien symbolique.
    Symlink,
    /// Périphérique, tube, prise : listé, jamais lu.
    Other,
}

/// Un inode lu et vérifié.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inode {
    /// Numéro.
    pub ino: u32,
    /// Genre.
    pub kind: FileType,
    /// Taille en octets.
    pub size: u64,
    /// Dernière modification (secondes depuis 1970).
    pub mtime: u32,
    pub(crate) flags: u32,
    /// `i_block` : racine de l'arbre d'étendues, cible d'un lien court ou
    /// début des données en ligne.
    pub(crate) block: [u8; 60],
    /// Suite des données en ligne (attribut `system.data`).
    pub(crate) extra: Vec<u8>,
    /// Graine des sommes des blocs de cet inode.
    pub(crate) seed: u32,
}

/// Un volume ext4 monté en lecture seule.
#[derive(Debug)]
pub struct Ext4<D> {
    pub(crate) dev: D,
    /// Premier octet du volume sur le périphérique.
    pub(crate) base: u64,
    /// Octets d'un bloc : 1 024, 2 048 ou 4 096.
    pub(crate) block_size: u64,
    /// Nombre de blocs.
    pub(crate) blocks: u64,
    first_data_block: u64,
    inodes: u32,
    inodes_per_group: u32,
    inode_size: usize,
    desc_size: usize,
    /// Graine des sommes, si `metadata_csum`.
    pub(crate) seed: Option<u32>,
    pub(crate) filetype: bool,
    uuid: [u8; 16],
}

/// Somme brute d'ext4 : CRC32C enchaîné, sans inversion finale.
pub(crate) fn chain(seed: u32, parts: &[&[u8]]) -> u32 {
    let mut sum = Crc32c::resume(seed);
    for part in parts {
        sum.update(part);
    }
    sum.state()
}

pub(crate) fn le16(bytes: &[u8], at: usize) -> Result<u16, Error> {
    at.checked_add(2)
        .and_then(|end| bytes.get(at..end))
        .and_then(|b| b.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or(Error::Corrupted("field out of bounds"))
}

pub(crate) fn le32(bytes: &[u8], at: usize) -> Result<u32, Error> {
    at.checked_add(4)
        .and_then(|end| bytes.get(at..end))
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(Error::Corrupted("field out of bounds"))
}

/// Deux moitiés de 32 bits.
pub(crate) fn wide(low: u32, high: u32) -> u64 {
    u64::from(low) | u64::from(high) << 32
}

/// Quotient et reste ; un diviseur nul (écarté au montage) est une
/// corruption, jamais une panique.
pub(crate) fn split(value: u64, by: u64) -> Result<(u64, u64), Error> {
    value
        .checked_div(by)
        .zip(value.checked_rem(by))
        .ok_or(Error::Corrupted("zero divisor"))
}

pub(crate) fn spend(budget: &mut Budget, blocks: u64) -> Result<(), Error> {
    budget.take(blocks).map_err(|_| Error::WorkLimit)
}

impl<D: BlockDevice> Ext4<D> {
    /// Monte le volume ext4 qui occupe `bytes` octets à l'octet `base` de
    /// `dev` (une partition, ou tout le périphérique).
    ///
    /// # Errors
    /// [`Error::NotExt4`], [`Error::Unsupported`], [`Error::NeedsRecovery`],
    /// [`Error::Corrupted`], [`Error::Io`].
    pub fn mount(dev: D, base: u64, bytes: u64) -> Result<Self, Error> {
        let mut sb = [0u8; 1024];
        let at = base.checked_add(1024).ok_or(Error::NotExt4)?;
        if bytes < 2048 {
            return Err(Error::NotExt4);
        }
        read_bytes(&dev, at, &mut sb).map_err(|_| Error::Io)?;
        if le16(&sb, 0x38)? != MAGIC {
            return Err(Error::NotExt4);
        }
        let (incompat, ro_compat) = (le32(&sb, 0x60)?, le32(&sb, 0x64)?);
        let csum = ro_compat & RO_COMPAT_METADATA_CSUM != 0;
        if csum && chain(u32::MAX, &[sb.get(..1020).unwrap_or(&[])]) != le32(&sb, 1020)? {
            return Err(Error::Corrupted("superblock checksum"));
        }
        let unknown = incompat & !INCOMPAT_SUPPORTED;
        if unknown != 0 {
            return Err(Error::Unsupported(Unsupported::Features(unknown)));
        }
        if incompat & INCOMPAT_RECOVER != 0 {
            return Err(Error::NeedsRecovery);
        }
        let log = le32(&sb, 0x18)?;
        if log > 2 {
            return Err(Error::Unsupported(Unsupported::BlockSize));
        }
        let block_size = 1024u64 << log;
        let wide_fs = incompat & INCOMPAT_64BIT != 0;
        let high = if wide_fs { le32(&sb, 0x150)? } else { 0 };
        let blocks = wide(le32(&sb, 0x04)?, high);
        let first_data_block = u64::from(le32(&sb, 0x14)?);
        let (per_group, inodes_per_group) = (le32(&sb, 0x20)?, le32(&sb, 0x28)?);
        let inodes = le32(&sb, 0x00)?;
        let bits = block_size.saturating_mul(8);
        let fits = blocks.checked_mul(block_size).is_some_and(|b| b <= bytes);
        if !fits
            || first_data_block >= blocks
            || per_group == 0
            || u64::from(per_group) > bits
            || inodes_per_group == 0
            || u64::from(inodes_per_group) > bits
        {
            return Err(Error::Corrupted("superblock geometry"));
        }
        let groups = blocks
            .saturating_sub(first_data_block)
            .div_ceil(u64::from(per_group));
        if groups.checked_mul(u64::from(inodes_per_group)) != Some(u64::from(inodes)) {
            return Err(Error::Corrupted("superblock inode count"));
        }
        let dynamic = le32(&sb, 0x4C)? >= 1;
        let inode_size = if dynamic {
            usize::from(le16(&sb, 0x58)?)
        } else {
            128
        };
        let desc_size = if wide_fs {
            usize::from(le16(&sb, 0xFE)?)
        } else {
            32
        };
        let block_bytes = usize::try_from(block_size).map_err(|_| Error::NotExt4)?;
        if !inode_size.is_power_of_two()
            || !(128..=block_bytes).contains(&inode_size)
            || !desc_size.is_power_of_two()
            || !(32..=1024).contains(&desc_size)
            || (wide_fs && desc_size < 64)
        {
            return Err(Error::Corrupted("superblock sizes"));
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(sb.get(0x68..0x78).ok_or(Error::NotExt4)?);
        let seed = if !csum {
            None
        } else if incompat & INCOMPAT_CSUM_SEED != 0 {
            Some(le32(&sb, 0x270)?)
        } else {
            Some(chain(u32::MAX, &[&uuid]))
        };
        Ok(Self {
            dev,
            base,
            block_size,
            blocks,
            first_data_block,
            inodes,
            inodes_per_group,
            inode_size,
            desc_size,
            seed,
            filetype: incompat & INCOMPAT_FILETYPE != 0,
            uuid,
        })
    }

    /// Identifiant du volume.
    pub const fn uuid(&self) -> [u8; 16] {
        self.uuid
    }

    /// Octets d'un bloc.
    pub const fn block_size(&self) -> u64 {
        self.block_size
    }

    /// Les sommes des métadonnées sont-elles vérifiées (`metadata_csum`) ?
    pub const fn checksums(&self) -> bool {
        self.seed.is_some()
    }

    /// Rend le périphérique.
    pub fn into_device(self) -> D {
        self.dev
    }

    /// Lit `buf.len()` octets à l'octet `offset` du bloc `block`.
    pub(crate) fn read(&self, block: u64, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset.checked_add(buf.len() as u64);
        if block >= self.blocks || end.is_none_or(|end| end > self.block_size) {
            return Err(Error::Corrupted("block out of the volume"));
        }
        let at = block
            .checked_mul(self.block_size)
            .and_then(|at| at.checked_add(offset))
            .and_then(|at| at.checked_add(self.base))
            .ok_or(Error::Corrupted("block out of the volume"))?;
        read_bytes(&self.dev, at, buf).map_err(|_| Error::Io)
    }

    /// Bloc de la table d'inodes du groupe `group`.
    fn inode_table(&self, group: u32, budget: &mut Budget) -> Result<u64, Error> {
        spend(budget, 1)?;
        let mut desc = vec![0u8; self.desc_size];
        let (per_block, _) = split(self.block_size, self.desc_size as u64)?;
        let (index, slot) = split(u64::from(group), per_block)?;
        let block = self
            .first_data_block
            .saturating_add(1)
            .saturating_add(index);
        let offset = slot.saturating_mul(self.desc_size as u64);
        self.read(block, offset, &mut desc)?;
        if let Some(seed) = self.seed {
            let (head, tail) = (
                desc.get(..0x1E).unwrap_or(&[]),
                desc.get(0x20..).unwrap_or(&[]),
            );
            let sum = chain(seed, &[&group.to_le_bytes(), head, &[0, 0], tail]);
            if sum & 0xFFFF != u32::from(le16(&desc, 0x1E)?) {
                return Err(Error::Corrupted("group descriptor checksum"));
            }
        }
        let high = if self.desc_size >= 64 {
            le32(&desc, 0x28)?
        } else {
            0
        };
        Ok(wide(le32(&desc, 0x08)?, high))
    }

    /// Lit l'inode `ino` et vérifie sa somme.
    ///
    /// # Errors
    /// [`Error::NotFound`] hors de la table ou inode libre,
    /// [`Error::Corrupted`], [`Error::Unsupported`]…
    pub fn inode(&self, ino: u32, budget: &mut Budget) -> Result<Inode, Error> {
        if ino == 0 || ino > self.inodes {
            return Err(Error::NotFound);
        }
        let index = ino.wrapping_sub(1);
        let (group, slot) = split(u64::from(index), u64::from(self.inodes_per_group))?;
        let group = u32::try_from(group).map_err(|_| Error::NotFound)?;
        let table = self.inode_table(group, budget)?;
        spend(budget, 1)?;
        let (blocks, offset) = split(slot.saturating_mul(self.inode_size as u64), self.block_size)?;
        let block = table.saturating_add(blocks);
        let mut raw = vec![0u8; self.inode_size];
        self.read(block, offset, &mut raw)?;

        // Un inode libre (jamais écrit, ou rendu) n'a ni mode ni somme à
        // vérifier : il n'existe pas.
        let mode = le16(&raw, 0x00)?;
        if mode == 0 {
            return Err(Error::NotFound);
        }
        let extra_size = if self.inode_size > 128 {
            usize::from(le16(&raw, 0x80)?)
        } else {
            0
        };
        let body = 128usize.saturating_add(extra_size);
        if body > self.inode_size {
            return Err(Error::Corrupted("inode extra size"));
        }
        let mut inode_seed = 0;
        if let Some(seed) = self.seed {
            let has_high = extra_size >= 4;
            let generation = raw.get(0x64..0x68).unwrap_or(&[]);
            inode_seed = chain(seed, &[&ino.to_le_bytes(), generation]);
            let (a, b) = (
                raw.get(..0x7C).unwrap_or(&[]),
                raw.get(0x7E..0x82).unwrap_or(&[]),
            );
            let rest = raw.get(0x84..).unwrap_or(&[]);
            let sum = if has_high {
                chain(inode_seed, &[a, &[0, 0], b, &[0, 0], rest])
            } else {
                chain(inode_seed, &[a, &[0, 0], raw.get(0x7E..).unwrap_or(&[])])
            };
            let stored_high = if has_high { le16(&raw, 0x82)? } else { 0 };
            let stored = wide(u32::from(le16(&raw, 0x7C)?), 0) | u64::from(stored_high) << 16;
            let mask = if has_high {
                u64::from(u32::MAX)
            } else {
                0xFFFF
            };
            if u64::from(sum) & mask != stored {
                return Err(Error::Corrupted("inode checksum"));
            }
        }

        let kind = match mode & 0xF000 {
            0x8000 => FileType::Regular,
            0x4000 => FileType::Directory,
            0xA000 => FileType::Symlink,
            _ => FileType::Other,
        };
        let flags = le32(&raw, 0x20)?;
        let mut block = [0u8; 60];
        block.copy_from_slice(raw.get(0x28..0x64).ok_or(Error::Corrupted("inode"))?);
        let extra = if flags & FLAG_INLINE != 0 {
            data::inline_extra(raw.get(body..).unwrap_or(&[]))?
        } else {
            Vec::new()
        };
        Ok(Inode {
            ino,
            kind,
            size: wide(le32(&raw, 0x04)?, le32(&raw, 0x6C)?),
            mtime: le32(&raw, 0x10)?,
            flags,
            block,
            extra,
            seed: inode_seed,
        })
    }
}
