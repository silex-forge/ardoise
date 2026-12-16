//! Du disque au volume : ce qu'un service de fichiers fait d'un disque
//! servi par un pilote de blocs.
//!
//! Le pilote sert un disque entier, par secteurs ([`Sectors`]). Ce crate en
//! tire le périphérique de blocs de 4 096 octets que lisent Ardoise et
//! ext4, borné à **une** partition choisie dans la table GPT par son type
//! et, si on la donne, son étiquette ([`find`]).
//!
//! Deux règles de sécurité sont tenues par les types, pas par l'usage :
//!
//! - **ext4 ne s'écrit pas.** [`Area`] n'a aucun chemin d'écriture : il ne
//!   demande au disque que [`Sectors`], qui ne sait que lire. Un service
//!   écrit sur `Sectors` seul ne peut pas écrire, quel que soit le droit
//!   que le pilote lui laisse.
//! - **Ardoise n'écrit que chez elle.** Le seul périphérique inscriptible,
//!   [`ArdoisePartition`], ne se construit que de deux façons. Par
//!   [`ardoise_partition`], sur un disque entier : partition du type
//!   [`ARDOISE_VOLUME`], seule de son espèce (ou de son étiquette), et
//!   déjà formatée Ardoise (un superbloc valide y est lu). Par
//!   [`granted`], quand le relais du pilote ne confie qu'une partition,
//!   en secteurs relatifs : la borne est alors aussi la sienne. Dans les
//!   deux cas, une écriture hors de ses blocs est refusée avant le disque.
//! - **On ne formate que le vierge.** Une partition confiée n'est écrite
//!   qu'après [`claim`] : montée si elle porte un volume Ardoise, formatée
//!   si elle ne porte aucune signature reconnue, refusée sinon, sans une
//!   écriture. [`ardoise_partition`] ne formate jamais.
//!
//! Dans le doute, refus : deux partitions qui conviennent
//! ([`DiskError::Ambiguous`]), une table abîmée, des secteurs d'une taille
//! que le lecteur GPT ne connaît pas. La table est lue par `gres-gpt`, la
//! brique commune de Silex.
//!
//! `no_std`, sans `unsafe`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod claim;

pub use claim::{ClaimError, Content, FOREIGN, Fresh, Origin, Signature, claim, examine};

use ardoise_core::{BlockDevice, BlockDeviceMut, Filesystem, IoError};
use ardoise_format::Block;
use gres_gpt::{Partition, ReadError, SectorRead, TABLE_BYTES_MAX};

/// Pourquoi la table GPT n'est pas crue (celle de `gres-gpt`).
pub use gres_gpt::Error as GptError;

/// Type de partition « système de fichiers Linux »
/// (0FC63DAF-8483-4772-8E79-3D69D8477DE4), tel qu'il est rangé sur le
/// disque.
pub const LINUX_FILESYSTEM: [u8; 16] = gres_gpt::LINUX_FILESYSTEM.0;

/// Taille du bloc des systèmes de fichiers, en octets.
const BLOCK: u64 = 4096;

/// Type de partition « volume Ardoise »
/// (AD324926-5D8C-402A-98C8-372AA0E8EE4B), tel qu'il est rangé sur le
/// disque.
pub const ARDOISE_VOLUME: [u8; 16] = [
    0x26, 0x49, 0x32, 0xAD, 0x8C, 0x5D, 0x2A, 0x40, 0x98, 0xC8, 0x37, 0x2A, 0xA0, 0xE8, 0xEE, 0x4B,
];

/// Un disque lu par secteurs entiers. C'est tout ce qu'un service en
/// lecture seule demande à son pilote.
pub trait Sectors {
    /// Taille d'un secteur, en octets : 512, 1 024, 2 048 ou 4 096.
    fn sector_bytes(&self) -> u32;
    /// Nombre de secteurs.
    fn sectors(&self) -> u64;
    /// Lit dans `buf`, qui fait un nombre entier de secteurs, à partir du
    /// secteur `lba`.
    ///
    /// # Errors
    /// [`IoError`] : refus ou échec du pilote ; `buf` est alors quelconque.
    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), IoError>;
}

/// Un disque qui s'écrit.
pub trait SectorsMut: Sectors {
    /// Le pilote laisse-t-il écrire ? Un point d'appel en lecture seule
    /// répond non.
    fn writable(&self) -> bool;
    /// Écrit `data`, un nombre entier de secteurs, à partir de `lba`.
    ///
    /// # Errors
    /// [`IoError`] : ce que le disque a écrit est alors inconnu.
    fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), IoError>;
    /// Fait écrire au disque ce qu'il garde en cache.
    ///
    /// # Errors
    /// [`IoError`].
    fn flush(&mut self) -> Result<(), IoError>;
    /// Le disque sait-il rendre ses écritures durables (`flush` honoré) ?
    fn durable(&self) -> bool;
}

impl<S: Sectors + ?Sized> Sectors for &S {
    fn sector_bytes(&self) -> u32 {
        (**self).sector_bytes()
    }
    fn sectors(&self) -> u64 {
        (**self).sectors()
    }
    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), IoError> {
        (**self).read(lba, buf)
    }
}

/// Pourquoi le disque ne donne pas de volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskError {
    /// Le disque annonce une taille de secteur ou un nombre de secteurs
    /// impossibles, ou la zone demandée n'est pas dedans.
    Geometry,
    /// Secteurs ni de 512 ni de 4 096 octets : la table n'est pas lue.
    SectorSize,
    /// Le disque n'a pas rendu la table.
    Io,
    /// La table de partitions est refusée.
    Table(GptError),
    /// Aucune partition de ce type (et de cette étiquette).
    NoPartition,
    /// Plusieurs partitions conviennent : aucune n'est prise.
    Ambiguous,
    /// La partition n'est pas formatée Ardoise.
    NotArdoise,
    /// Le pilote ne laisse pas écrire.
    ReadOnly,
}

/// Une zone d'un disque, lue par blocs de 4 096 octets. **Aucune
/// écriture** : ce type ne demande au disque que de lire.
///
/// Une zone qui ne finit pas sur un bloc entier a un dernier bloc partiel,
/// dont la fin se lit comme des zéros : rien n'est lu hors de la zone.
#[derive(Debug)]
pub struct Area<S> {
    disk: S,
    /// Premier secteur de la zone.
    first: u64,
    /// Secteurs de la zone.
    count: u64,
    /// Octets d'un secteur.
    sector: u64,
}

impl<S: Sectors> Area<S> {
    /// La zone de `bytes` octets qui commence à l'octet `first_byte` du
    /// disque.
    ///
    /// # Errors
    /// [`DiskError::Geometry`] : géométrie impossible, zone vide, qui ne
    /// tombe pas sur des secteurs entiers ou qui sort du disque.
    pub fn new(disk: S, first_byte: u64, bytes: u64) -> Result<Self, DiskError> {
        let sector = u64::from(disk.sector_bytes());
        if !matches!(sector, 512 | 1024 | 2048 | 4096) {
            return Err(DiskError::Geometry);
        }
        let total = disk.sectors();
        if total == 0 || total > (u64::MAX >> 1).checked_div(sector).unwrap_or(0) {
            return Err(DiskError::Geometry);
        }
        if bytes == 0 || !first_byte.is_multiple_of(sector) || !bytes.is_multiple_of(sector) {
            return Err(DiskError::Geometry);
        }
        let (Some(first), Some(count)) =
            (first_byte.checked_div(sector), bytes.checked_div(sector))
        else {
            return Err(DiskError::Geometry);
        };
        match first.checked_add(count) {
            Some(end) if end <= total => Ok(Self {
                disk,
                first,
                count,
                sector,
            }),
            _ => Err(DiskError::Geometry),
        }
    }

    /// Le disque entier.
    ///
    /// # Errors
    /// [`DiskError::Geometry`].
    pub fn whole(disk: S) -> Result<Self, DiskError> {
        let bytes = disk
            .sectors()
            .checked_mul(u64::from(disk.sector_bytes()))
            .ok_or(DiskError::Geometry)?;
        Self::new(disk, 0, bytes)
    }

    /// Taille de la zone, en octets.
    pub fn bytes(&self) -> u64 {
        // Tient dans 63 bits : vérifié à la construction.
        self.count.saturating_mul(self.sector)
    }

    /// Premier octet de la zone sur le disque.
    pub fn first_byte(&self) -> u64 {
        self.first.saturating_mul(self.sector)
    }

    /// Rend le disque.
    pub fn into_disk(self) -> S {
        self.disk
    }

    /// Les secteurs du bloc `index` qui sont dans la zone : premier secteur
    /// sur le disque, et nombre.
    fn span(&self, index: u64) -> Option<(u64, u64)> {
        let per_block = BLOCK.checked_div(self.sector)?;
        let start = index.checked_mul(per_block)?;
        if start >= self.count {
            return None;
        }
        Some((
            self.first.checked_add(start)?,
            per_block.min(self.count.checked_sub(start)?),
        ))
    }
}

impl<S: Sectors> BlockDevice for Area<S> {
    fn block_count(&self) -> u64 {
        self.bytes().div_ceil(BLOCK)
    }

    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        let (lba, sectors) = self.span(index).ok_or(IoError)?;
        let len = usize::try_from(sectors.saturating_mul(self.sector)).map_err(|_| IoError)?;
        let (inside, outside) = buf.split_at_mut(len);
        outside.fill(0);
        self.disk.read(lba, inside)
    }
}

/// Une partition trouvée : sa place sur le disque, en octets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// Premier octet.
    pub first_byte: u64,
    /// Taille.
    pub bytes: u64,
}

/// Le disque vu par le lecteur GPT de Grès.
struct Reader<'a, S: ?Sized>(&'a S);

impl<S: Sectors + ?Sized> SectorRead for Reader<'_, S> {
    type Error = IoError;

    fn sector_size(&self) -> usize {
        usize::try_from(self.0.sector_bytes()).unwrap_or(0)
    }

    fn sector_count(&self) -> u64 {
        self.0.sectors()
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.0.read(lba, buf)
    }
}

/// La partition qui convient, seule de son espèce : type `kind` et, si
/// `label` est donnée, ce nom exact.
///
/// # Errors
/// [`DiskError`] ; deux partitions qui conviennent sont
/// [`DiskError::Ambiguous`], jamais « la première ».
pub fn find<S: Sectors>(
    disk: &S,
    kind: &[u8; 16],
    label: Option<&str>,
) -> Result<Found, DiskError> {
    let sector = u64::from(disk.sector_bytes());
    if sector != 512 && sector != 4096 {
        return Err(DiskError::SectorSize);
    }
    // Une géométrie impossible est refusée avant toute lecture.
    Area::whole(disk)?;
    // Toute table, au plus 128 entrées de 512 octets : 64 Kio, le temps de
    // la lire.
    let mut buf = alloc::vec![0u8; TABLE_BYTES_MAX];
    let table = gres_gpt::read(&mut Reader(disk), &mut buf).map_err(|e| match e {
        ReadError::Device(IoError) => DiskError::Io,
        ReadError::Gpt(GptError::SectorSize) => DiskError::SectorSize,
        ReadError::Gpt(e) => DiskError::Table(e),
    })?;
    let mut found = None;
    for partition in table.partitions() {
        if partition.kind.0 != *kind || !label.is_none_or(|label| named(&partition, label)) {
            continue;
        }
        if found.is_some() {
            return Err(DiskError::Ambiguous);
        }
        found = Some(partition);
    }
    let partition = found.ok_or(DiskError::NoPartition)?;
    // `gres-gpt` a vérifié que les deux tiennent sur 64 bits.
    Ok(Found {
        first_byte: partition
            .first
            .checked_mul(sector)
            .ok_or(DiskError::Geometry)?,
        bytes: partition
            .sectors
            .checked_mul(sector)
            .ok_or(DiskError::Geometry)?,
    })
}

/// Le nom de la partition est-il exactement `label` ?
fn named(partition: &Partition, label: &str) -> bool {
    partition.name().iter().copied().eq(label.encode_utf16())
}

/// La partition « système de fichiers Linux » du disque, en lecture seule.
/// Que ce soit bien de l'ext4 lisible, le montage le dira.
///
/// # Errors
/// [`DiskError`].
pub fn linux_area<S: Sectors>(disk: S, label: Option<&str>) -> Result<Area<S>, DiskError> {
    let partition = find(&disk, &LINUX_FILESYSTEM, label)?;
    Area::new(disk, partition.first_byte, partition.bytes)
}

/// La partition où Ardoise écrit, seul périphérique inscriptible de ce
/// crate. Elle ne se construit que par [`ardoise_partition`] (choisie dans
/// la table d'un disque entier, déjà formatée) ou par [`granted`] (confiée
/// en entier par le relais du pilote).
#[derive(Debug)]
pub struct ArdoisePartition<S> {
    area: Area<S>,
    /// Blocs entiers de la partition.
    blocks: u64,
}

impl<S: Sectors> ArdoisePartition<S> {
    /// Premier octet de la partition sur le disque.
    pub fn first_byte(&self) -> u64 {
        self.area.first_byte()
    }

    /// Rend le disque.
    pub fn into_disk(self) -> S {
        self.area.into_disk()
    }
}

impl<S: Sectors> BlockDevice for ArdoisePartition<S> {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        if index >= self.blocks {
            return Err(IoError);
        }
        self.area.read_block(index, buf)
    }
}

impl<S: SectorsMut> BlockDeviceMut for ArdoisePartition<S> {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        // La borne d'abord : hors de la partition, le disque n'entend rien.
        if index >= self.blocks {
            return Err(IoError);
        }
        let (lba, _) = self.area.span(index).ok_or(IoError)?;
        self.area.disk.write(lba, data)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.area.disk.flush()
    }

    fn durable(&self) -> bool {
        self.area.disk.durable()
    }
}

/// La partition Ardoise du disque, pour y écrire : du type
/// [`ARDOISE_VOLUME`], seule à convenir, et déjà formatée (un superbloc
/// Ardoise valide y est lu avant de la rendre). Rien n'est écrit ici.
///
/// # Errors
/// [`DiskError::ReadOnly`] si le pilote ne laisse pas écrire,
/// [`DiskError::NotArdoise`] si la partition ne porte pas un volume
/// Ardoise, et les refus de [`find`].
pub fn ardoise_partition<S: SectorsMut>(
    disk: S,
    label: Option<&str>,
) -> Result<ArdoisePartition<S>, DiskError> {
    if !disk.writable() {
        return Err(DiskError::ReadOnly);
    }
    let partition = find(&disk, &ARDOISE_VOLUME, label)?;
    let area = Area::new(disk, partition.first_byte, partition.bytes)?;
    let blocks = area.bytes() / BLOCK;
    let partition = ArdoisePartition { area, blocks };
    if Filesystem::mount(&partition).is_err() {
        return Err(DiskError::NotArdoise);
    }
    Ok(partition)
}

/// La partition que le relais du pilote confie **en entier**, pour y
/// écrire : le relais n'en sert pas d'autre, en secteurs relatifs, et
/// c'est lui qui a vérifié son type. Rien n'est lu ni écrit ici, et rien
/// ne dit ce qu'elle porte : c'est l'affaire de [`claim`], avant la
/// première écriture.
///
/// # Errors
/// [`DiskError::ReadOnly`] si le relais ne laisse pas écrire,
/// [`DiskError::Geometry`] pour une géométrie impossible.
pub fn granted<S: SectorsMut>(disk: S) -> Result<ArdoisePartition<S>, DiskError> {
    if !disk.writable() {
        return Err(DiskError::ReadOnly);
    }
    let area = Area::whole(disk)?;
    let blocks = area.bytes() / BLOCK;
    Ok(ArdoisePartition { area, blocks })
}
