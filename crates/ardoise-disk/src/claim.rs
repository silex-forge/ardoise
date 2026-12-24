//! La partition confiée en entier : ce qu'elle porte, et ce qu'on en fait.
//!
//! Le relais du pilote confie **une** partition, en blocs relatifs, avec
//! le droit d'y écrire ([`crate::granted`]). Avant la première écriture,
//! [`examine`] dit ce qu'elle porte, et [`claim`] décide :
//!
//! - un volume Ardoise qui se monte : on le monte, sans rien écrire ;
//! - **vierge**, c'est-à-dire sans aucune signature reconnue (l'une des
//!   signatures de [`FOREIGN`], cherchées d'abord, en quelques lectures ;
//!   puis la marque d'Ardoise en tête de l'un de ses secteurs, où qu'il
//!   soit — un volume plus petit que sa partition a ses miroirs ailleurs
//!   qu'à la fin —, cherchée dans toute la partition, une fois, avant de
//!   la formater) : on la formate ;
//! - un formatage coupé pendant l'écriture de son premier superbloc, ou
//!   un effacement coupé (l'activation du chiffrement pose sa marque au
//!   bloc 0 avant d'effacer quoi que ce soit) : on reformate, il n'y a
//!   plus rien à perdre ;
//! - tout le reste : refus, sans une écriture. Une partition qui porte la
//!   marque d'Ardoise mais ne se monte pas n'est **jamais** reformatée, et
//!   un bloc qui ne se lit pas n'est jamais pris pour un bloc vide.
//!
//! Vierge ne veut pas dire nulle : une partition fraîchement créée garde
//! les octets de sa vie d'avant. Ce qui autorise à l'écrire, c'est le type
//! de la partition, vérifié par qui la confie ; les signatures ne sont
//! qu'un garde-fou de plus, et leur liste est finie (ni ZFS, ni un swap à
//! pages de plus de 4 096 octets n'y sont).

use ardoise_core::{
    BUILD_GENERATION, BlockDevice, BlockDeviceMut, BuildError, BuildOptions, Dir, Error,
    Filesystem, FsWriter, WriteOptions, build,
};
use ardoise_format::{
    BLOCK_SIZE, Block, FormatError, MAGIC, MIN_VOLUME_BLOCKS, Superblock, claimed_generation,
    is_erasing, positions,
};

/// La signature d'un autre : son nom, l'octet où elle commence dans la
/// partition, ses octets.
pub type Signature = (&'static str, u64, &'static [u8]);

/// Les signatures reconnues, toutes dans les blocs 0, 1, 8 et 16. La
/// première qui s'y trouve donne son nom au refus.
pub const FOREIGN: &[Signature] = &[
    ("LUKS", 0, b"LUKS\xba\xbe"),
    ("XFS", 0, b"XFSB"),
    ("SquashFS", 0, b"hsqs"),
    ("NTFS", 3, b"NTFS    "),
    ("exFAT", 3, b"EXFAT   "),
    ("LVM", 0, b"LABELONE"),
    ("LVM", 512, b"LABELONE"),
    ("LVM", 1024, b"LABELONE"),
    ("LVM", 1536, b"LABELONE"),
    ("GPT", 512, b"EFI PART"),
    ("GPT", 4096, b"EFI PART"),
    ("secteur d'amorçage", 510, b"\x55\xaa"),
    ("F2FS", 1024, b"\x10\x20\xf5\xf2"),
    ("EROFS", 1024, b"\xe2\xe1\xf5\xe0"),
    ("ext2, ext3 ou ext4", 1080, b"\x53\xef"),
    ("swap", 4086, b"SWAPSPACE2"),
    ("swap", 4086, b"SWAP-SPACE"),
    (
        "bcachefs",
        4120,
        b"\xc6\x85\x73\xf6\x4e\x1a\x45\xca\x82\x65\xf5\x7f\x48\xba\x6d\x81",
    ),
    ("ISO 9660", 32769, b"CD001"),
    ("Btrfs", 65600, b"_BHRfS_M"),
];

/// Les blocs où se lisent les signatures de [`FOREIGN`].
const FOREIGN_BLOCKS: [u64; 4] = [0, 1, 8, 16];

const BLOCK: u64 = BLOCK_SIZE as u64;

/// Ce que porte la partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// Aucune signature reconnue.
    Blank,
    /// Un formatage coupé pendant l'écriture de son premier superbloc
    /// (rien n'y a jamais été validé), ou un effacement coupé avant la fin
    /// du reformatage qu'il préparait (0.22.0) : à reformater.
    Unfinished,
    /// Un volume Ardoise, qui se monte.
    Ardoise,
    /// La marque d'Ardoise, mais le volume ne se monte pas : voici
    /// pourquoi.
    Broken(Error),
    /// La signature d'un autre : son nom.
    Foreign(&'static str),
}

/// D'où vient le volume rendu par [`claim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// La partition était vierge : elle vient d'être formatée.
    Formatted,
    /// Elle portait déjà ce volume.
    Mounted,
}

/// Pourquoi la partition n'est pas prise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimError {
    /// Un bloc à regarder ne se lit pas.
    Io,
    /// Trop petite pour un volume.
    TooSmall,
    /// Elle porte la signature d'un autre.
    Foreign(&'static str),
    /// Elle porte la marque d'Ardoise et ne se monte pas.
    Broken(Error),
    /// Vierge, mais le disque ne promet pas de garder ses écritures.
    Volatile,
    /// Le formatage a échoué.
    Build(BuildError),
    /// Le volume, examiné ou formaté à l'instant, ne se monte pas.
    Mount(Error),
}

/// Ce qu'on met dans une partition vierge.
#[derive(Clone, Copy, Debug)]
pub struct Fresh<'a> {
    /// L'arborescence de départ.
    pub root: &'a Dir,
    /// UUID du volume.
    pub uuid: [u8; 16],
    /// Heure de création (ns UTC).
    pub time: u64,
}

fn read<D: BlockDevice>(dev: &D, index: u64) -> Result<Block, ClaimError> {
    let mut block = [0u8; BLOCK_SIZE];
    dev.read_block(index, &mut block)
        .map_err(|_| ClaimError::Io)?;
    Ok(block)
}

/// La signature de `FOREIGN` que porte ce bloc, s'il en porte une.
fn foreign(index: u64, block: &Block) -> Option<&'static str> {
    FOREIGN.iter().find_map(|&(name, at, mark)| {
        if at.checked_div(BLOCK)? != index {
            return None;
        }
        let start = usize::try_from(at.checked_rem(BLOCK)?).ok()?;
        let found = block.get(start..start.checked_add(mark.len())?)?;
        (found == mark).then_some(name)
    })
}

/// Taille d'un secteur : un volume posé par un outil de partitionnement
/// commence à une limite de secteur, pas forcément de bloc.
const SECTOR: usize = 512;

/// Les secteurs de `block` qui commencent par la marque d'Ardoise.
fn marked_sectors(block: &Block) -> impl Iterator<Item = usize> + '_ {
    block
        .chunks(SECTOR)
        .enumerate()
        .filter(|(_, sector)| sector.starts_with(&MAGIC))
        .map(|(index, _)| index)
}

/// Avant de reformater une partition dont l'effacement a été coupé
/// (marque au bloc 0) : efface les superblocs que l'ancien volume y a
/// peut-être encore. La construction n'écrit que les deux places de sa
/// génération ; aux deux autres, un superbloc de l'ancien volume, de
/// génération plus haute, l'emporterait au montage, et c'est l'ancien
/// volume — sur un arbre en partie réécrit — qui serait servi comme neuf
/// (0.22.0). La marque reste au bloc 0 jusqu'à la fin de la construction :
/// coupé ici, tout reprend. Une partition vierge n'a rien à ces places.
fn forget<D: BlockDeviceMut>(dev: &mut D) -> Result<(), BuildError> {
    let mut first = [0u8; BLOCK_SIZE];
    dev.read_block(0, &mut first).map_err(|_| BuildError::Io)?;
    if !is_erasing(&first) {
        return Ok(());
    }
    for place in positions(dev.block_count()) {
        if place != 0 {
            dev.write_block(place, &[0; BLOCK_SIZE])
                .map_err(|_| BuildError::Io)?;
        }
    }
    dev.flush().map_err(|_| BuildError::Io)
}

/// Dit ce que porte la partition. Ne demande au périphérique que de lire.
///
/// # Errors
/// [`ClaimError::TooSmall`], et [`ClaimError::Io`] si l'un des blocs à
/// regarder ne se lit pas : dans le doute, rien n'est dit vierge.
pub fn examine<D: BlockDevice>(dev: &D) -> Result<Content, ClaimError> {
    let blocks = dev.block_count();
    if blocks < MIN_VOLUME_BLOCKS {
        return Err(ClaimError::TooSmall);
    }
    // Un effacement coupé (activation du chiffrement) : la partition
    // n'est plus un volume, quoi que portent encore ses autres blocs
    // (relecture de la 0.22.0, M4). Elle est reformatée.
    if is_erasing(&read(dev, 0)?) {
        return Ok(Content::Unfinished);
    }
    let why = match Filesystem::mount(dev) {
        Ok(_) => return Ok(Content::Ardoise),
        Err(e) => e,
    };
    // La marque d'Ardoise, à chacune des quatre places.
    let places = positions(blocks);
    let mut marks = [None; 4];
    let mut primary = [0u8; BLOCK_SIZE];
    for (mark, &place) in marks.iter_mut().zip(places.iter()) {
        let block = read(dev, place)?;
        *mark = claimed_generation(&block);
        if place == 1 {
            primary = block;
        }
    }
    // Le formatage écrit le superbloc primaire de la génération de
    // construction (bloc 1), puis son miroir. Coupé pendant le premier, il
    // laisse cette seule marque, à la somme fausse.
    let unfinished = marks == [None, Some(BUILD_GENERATION), None, None]
        && Superblock::decode(&primary, 1, blocks) == Err(FormatError::BadSuperblockChecksum);
    if marks != [None; 4] && !unfinished {
        return Ok(Content::Broken(why));
    }
    // Les signatures des autres **avant** tout balayage : la partition
    // d'un autre système est refusée en quelques lectures, à chaque
    // démarrage, sans être lue en entier, et un bloc illisible en son
    // milieu n'y change rien (relecture de la 0.22.0, M3 et m1).
    for index in FOREIGN_BLOCKS {
        if let Some(name) = foreign(index, &read(dev, index)?) {
            return Ok(Content::Foreign(name));
        }
    }
    // Reste une partition qui va être formatée. Un volume plus petit que
    // sa partition (agrandie après le formatage) a ses miroirs à la fin
    // du **volume**, pas aux places regardées ci-dessus : ses deux
    // premiers blocs perdus, rien ne le signalait, et il était reformaté
    // (constat A8 de l'audit du 2026-12-24). Avant de dire vierge, la
    // marque est donc cherchée dans toute la partition, en tête de chaque
    // secteur de 512 octets (un volume décalé d'un nombre de secteurs qui
    // n'est pas un multiple du bloc s'y trouve aussi, m2) : une lecture
    // entière, faite seulement ici, avant un formatage. Une partition
    // dite abîmée la refait à chaque démarrage, jusqu'à la première
    // marque.
    for index in 0..blocks {
        let block = read(dev, index)?;
        let place = places.contains(&index);
        if marked_sectors(&block).any(|sector| !(place && sector == 0)) {
            return Ok(Content::Broken(why));
        }
    }
    Ok(if unfinished {
        Content::Unfinished
    } else {
        Content::Blank
    })
}

/// Prend la partition : la monte si elle porte un volume Ardoise, la
/// formate avec `fresh` si elle est vierge, la refuse sinon. Un refus
/// n'écrit rien.
///
/// Le volume monté peut être en lecture seule (disque qui ne garde pas
/// ses écritures, fonction inconnue) : voir [`FsWriter::read_only`].
///
/// # Errors
/// Voir [`ClaimError`].
pub fn claim<D: BlockDeviceMut>(
    mut dev: D,
    fresh: &Fresh<'_>,
    opts: WriteOptions,
) -> Result<(FsWriter<D>, Origin), ClaimError> {
    let origin = match examine(&dev)? {
        Content::Ardoise => Origin::Mounted,
        Content::Broken(why) => return Err(ClaimError::Broken(why)),
        Content::Foreign(name) => return Err(ClaimError::Foreign(name)),
        Content::Blank | Content::Unfinished => {
            if !dev.durable() && !opts.allow_volatile {
                return Err(ClaimError::Volatile);
            }
            let options = BuildOptions {
                total_blocks: dev.block_count(),
                uuid: fresh.uuid,
                time: fresh.time,
                reserved_blocks: None,
            };
            forget(&mut dev).map_err(ClaimError::Build)?;
            build(&mut dev, fresh.root, &options).map_err(ClaimError::Build)?;
            Origin::Formatted
        }
    };
    let writer = FsWriter::mount(dev, opts).map_err(ClaimError::Mount)?;
    Ok((writer, origin))
}
