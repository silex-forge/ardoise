//! Cibles des formats des autres : table GPT et volume ext4, abîmés puis
//! relus. Invariants : jamais de panique, jamais plus de travail que le
//! budget, jamais une partition hors du disque. La table est lue par
//! `ardoise_disk::find`, donc par `gres-gpt` derrière l'adaptateur
//! d'Ardoise.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ardoise_core::{BlockDevice, Budget, IoError};
use ardoise_disk::{ARDOISE_VOLUME, DiskError, LINUX_FILESYSTEM, Sectors, find};
use ardoise_ext4::{Error, Ext4, FileType, ROOT_INODE};
use ardoise_format::{BLOCK_SIZE, Block};
use gres_crc32::crc32;

use crate::rng::{Rng, RngExt};
use crate::targets::Outcome;

/// Blocs lus par cas, au plus.
const WORK: u64 = 20_000;
/// Octets du disque de la cible `gpt`.
const GPT_DISK: usize = 1 << 20;
/// Octets d'un secteur du disque de la cible `gpt`.
const SECTOR: u64 = 512;

/// Un octet abîmé : zéro, tout à un, un bit retourné, ou quelconque.
fn spoil(rng: &mut Rng, old: u8) -> u8 {
    match rng.below(4) {
        0 => 0,
        1 => 0xFF,
        2 => old ^ (1 << rng.below(8)),
        _ => (rng.next_u64() >> 56) as u8,
    }
}

/// Un disque sain : en-tête au secteur 1, 8 entrées de 128 octets au
/// secteur 2, deux partitions, Linux puis Ardoise.
fn gpt_disk() -> Vec<u8> {
    let mut disk = vec![0u8; GPT_DISK];
    let sectors = (GPT_DISK as u64) / SECTOR;
    let parts = [
        (LINUX_FILESYSTEM, 64u64, 1023u64),
        (ARDOISE_VOLUME, 1024, sectors - 64),
    ];
    for (slot, (kind, first, last)) in parts.iter().enumerate() {
        let at = 1024 + slot * 128;
        disk[at..at + 16].copy_from_slice(kind);
        disk[at + 16] = slot as u8 + 1;
        disk[at + 32..at + 40].copy_from_slice(&first.to_le_bytes());
        disk[at + 40..at + 48].copy_from_slice(&last.to_le_bytes());
    }
    let header = &mut disk[512..1024];
    header[..8].copy_from_slice(b"EFI PART");
    header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    header[12..16].copy_from_slice(&92u32.to_le_bytes());
    header[24..32].copy_from_slice(&1u64.to_le_bytes());
    header[32..40].copy_from_slice(&(sectors - 1).to_le_bytes());
    header[40..48].copy_from_slice(&34u64.to_le_bytes());
    header[48..56].copy_from_slice(&(sectors - 34).to_le_bytes());
    header[72..80].copy_from_slice(&2u64.to_le_bytes());
    header[80..84].copy_from_slice(&8u32.to_le_bytes());
    header[84..88].copy_from_slice(&128u32.to_le_bytes());
    gpt_seal(&mut disk);
    disk
}

/// Recalcule les deux sommes, d'après les champs tels qu'ils sont (bornés :
/// ils sont peut-être abîmés).
fn gpt_seal(disk: &mut [u8]) {
    let field = |disk: &[u8], at: usize| {
        u32::from_le_bytes(disk[512 + at..512 + at + 4].try_into().unwrap()) as usize
    };
    let first = u64::from_le_bytes(disk[512 + 72..512 + 80].try_into().unwrap());
    let bytes = field(disk, 80).saturating_mul(field(disk, 84));
    let start = usize::try_from(first.saturating_mul(SECTOR)).unwrap_or(usize::MAX);
    if let Some(table) = start
        .checked_add(bytes)
        .and_then(|end| disk.get(start..end))
    {
        let sum = crc32(table);
        disk[512 + 88..512 + 92].copy_from_slice(&sum.to_le_bytes());
    }
    let size = field(disk, 12).min(512);
    disk[512 + 16..512 + 20].fill(0);
    let sum = crc32(&disk[512..512 + size]);
    disk[512 + 16..512 + 20].copy_from_slice(&sum.to_le_bytes());
}

/// Cible `gpt` : en-tête et entrées abîmés, sommes recalculées trois fois
/// sur quatre pour que les bornes soient atteintes.
pub fn gpt(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let mut disk = gpt_disk();
    for _ in 0..=rng.below(4) {
        // L'en-tête (92 octets utiles) ou les deux premières entrées.
        let at = if rng.one_in(2) {
            512 + rng.index(96)
        } else {
            1024 + rng.index(256)
        };
        disk[at] = spoil(&mut rng, disk[at]);
    }
    if !rng.one_in(4) {
        gpt_seal(&mut disk);
    }
    let disk = Slice(&disk);
    let mut seen = Vec::new();
    for (name, kind) in [("linux", &LINUX_FILESYSTEM), ("ardoise", &ARDOISE_VOLUME)] {
        match find(&disk, kind, None) {
            Ok(found) => {
                let end = found.first_byte.checked_add(found.bytes);
                assert!(
                    found.bytes > 0
                        && found.first_byte >= 2 * SECTOR
                        && end.is_some_and(|end| end <= GPT_DISK as u64),
                    "partition hors du disque : {found:?}"
                );
                seen.push(name.to_string());
            }
            Err(DiskError::Io) => panic!("le disque en mémoire ne refuse aucune lecture"),
            Err(e) => seen.push(format!("{e:?}")),
        }
    }
    Outcome::plain(seen.join(","))
}

/// Un disque en mémoire, lu par secteurs de 512 octets ; une lecture hors
/// de lui fait échouer la cible.
struct Slice<'a>(&'a [u8]);

impl Sectors for Slice<'_> {
    fn sector_bytes(&self) -> u32 {
        SECTOR as u32
    }

    fn sectors(&self) -> u64 {
        self.0.len() as u64 / SECTOR
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let at = usize::try_from(lba * SECTOR).unwrap();
        buf.copy_from_slice(&self.0[at..at + buf.len()]);
        Ok(())
    }
}

/// Les images faites par `scripts/images-ext4.sh` (e2fsprogs), fabriquées
/// à la demande.
fn images() -> &'static [(&'static str, Vec<u8>)] {
    static IMAGES: OnceLock<Vec<(&'static str, Vec<u8>)>> = OnceLock::new();
    IMAGES.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir: PathBuf = root.join("target/ext4-images");
        if !dir.join("pret").exists() {
            let made = std::process::Command::new(root.join("scripts/images-ext4.sh"))
                .arg(&dir)
                .output()
                .expect("scripts/images-ext4.sh (e2fsprogs, python3) est nécessaire à cette cible");
            assert!(
                made.status.success(),
                "{}",
                String::from_utf8_lossy(&made.stderr)
            );
        }
        // Sans sommes d'abord : ses mutations atteignent les analyseurs.
        ["sanssomme", "enligne", "petit", "defaut", "sansjournal"]
            .into_iter()
            .map(|name| {
                let bytes = std::fs::read(dir.join(format!("{name}.img"))).unwrap();
                (name, bytes)
            })
            .collect()
    })
}

/// Une image et quelques octets remplacés, sans la copier.
struct Patched<'a> {
    bytes: &'a [u8],
    patches: Vec<(usize, u8)>,
}

impl BlockDevice for Patched<'_> {
    fn block_count(&self) -> u64 {
        (self.bytes.len() / BLOCK_SIZE) as u64
    }

    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        let at = usize::try_from(index)
            .ok()
            .and_then(|index| index.checked_mul(BLOCK_SIZE))
            .ok_or(IoError)?;
        let block = self.bytes.get(at..at + BLOCK_SIZE).ok_or(IoError)?;
        buf.copy_from_slice(block);
        for &(patch, value) in &self.patches {
            if (at..at + BLOCK_SIZE).contains(&patch) {
                buf[patch - at] = value;
            }
        }
        Ok(())
    }
}

/// Parcourt tout le volume : dossiers, fichiers, liens. Rend la première
/// erreur.
fn walk<D: BlockDevice>(
    fs: &Ext4<D>,
    ino: u32,
    depth: u32,
    budget: &mut Budget,
) -> Result<(), Error> {
    let inode = fs.inode(ino, budget)?;
    match inode.kind {
        FileType::Directory if depth < 6 => {
            let mut children = Vec::new();
            fs.for_each(&inode, budget, &mut |entry| {
                children.push(entry.ino);
                children.len() < 2000
            })?;
            for child in children {
                walk(fs, child, depth + 1, budget)?;
            }
        }
        FileType::Regular => {
            let mut buf = [0u8; 8192];
            let mut at = 0;
            while at < inode.size.min(1 << 22) {
                let n = fs.read_at(&inode, at, &mut buf, budget)?;
                assert!(n > 0 && n <= buf.len(), "lecture de {n} octets");
                at += n as u64;
            }
        }
        FileType::Symlink => {
            let mut buf = [0u8; 4096];
            let n = fs.read_link(&inode, &mut buf, budget)?;
            assert!(n <= buf.len());
        }
        _ => {}
    }
    Ok(())
}

fn ext4_label(error: Error) -> String {
    match error {
        Error::Corrupted(what) => format!("Corrupted({what})"),
        Error::Unsupported(_) => "Unsupported".to_string(),
        other => format!("{other:?}"),
    }
}

/// Cible `ext4` : une image de `mke2fs`, de 1 à 6 octets abîmés dans ses
/// métadonnées, montée puis parcourue en entier sous un budget.
pub fn ext4(seed: u64) -> Outcome {
    // Miri ne lance pas `mke2fs` : la cible ne tourne que sur l'hôte.
    if cfg!(miri) {
        return Outcome::plain("skipped");
    }
    let mut rng = Rng::new(seed);
    let images = images();
    // Deux cas sur cinq sur l'image sans sommes.
    let (_, bytes) = &images[[0, 0, 1, 2, 3][rng.index(5)]];
    let mut patches = Vec::new();
    for _ in 0..=rng.below(6) {
        // Superbloc, descripteurs, tables d'inodes, dossiers : le début du
        // volume. Une fois sur huit, n'importe où.
        let span = if rng.one_in(8) {
            bytes.len()
        } else {
            700 << 10
        };
        let at = rng.index(span.min(bytes.len()));
        patches.push((at, spoil(&mut rng, bytes[at])));
    }
    let disk = Patched { bytes, patches };
    let fs = match Ext4::mount(disk, 0, bytes.len() as u64) {
        Ok(fs) => fs,
        Err(e) => return Outcome::plain(format!("mount:{}", ext4_label(e))),
    };
    let mut budget = Budget::new(WORK);
    let walked = walk(&fs, ROOT_INODE, 0, &mut budget);
    assert!(budget.used() <= WORK, "budget dépassé : {}", budget.used());
    match walked {
        Ok(()) => Outcome::plain("accepted"),
        Err(e) => Outcome::plain(ext4_label(e)),
    }
}
