//! Du disque au volume, contre un faux service de blocs : il tient le
//! compte de chaque lecture et de chaque écriture qu'il entend, et refuse
//! comme le fera le pilote (hors du disque, transfert plus grand que la
//! fenêtre, écriture sur un point d'appel en lecture seule).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    missing_docs
)]

use std::cell::RefCell;
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildOptions, Dir, Entry, Filesystem, FsWriter, IoError,
    MemDevice, WriteOptions, build,
};
use ardoise_disk::{
    ARDOISE_VOLUME, Area, DiskError, GptError, LINUX_FILESYSTEM, Sectors, SectorsMut,
    ardoise_partition, find, linux_area,
};
use ardoise_format::ObjectKind;
use gres_crc32::crc32;

/// Fenêtre la plus grande qu'un client confie au pilote : un transfert ne
/// la dépasse pas.
const WINDOW_MAX: usize = 1 << 20;

#[derive(Debug)]
struct State {
    bytes: Vec<u8>,
    sector: usize,
    writable: bool,
    /// Lectures servies : premier secteur, nombre.
    reads: Vec<(u64, u64)>,
    /// Écritures servies.
    writes: Vec<(u64, u64)>,
    /// Demandes refusées.
    refused: u64,
    flushes: u64,
    /// Le disque dit-il tenir ses écritures ?
    durable: bool,
}

/// Le faux service de blocs ; chaque double désigne le même disque.
#[derive(Clone, Debug)]
struct Blocks(Rc<RefCell<State>>);

impl Blocks {
    fn new(bytes: Vec<u8>, sector: usize, writable: bool) -> Self {
        assert_eq!(bytes.len() % sector, 0);
        Self(Rc::new(RefCell::new(State {
            bytes,
            sector,
            writable,
            reads: Vec::new(),
            writes: Vec::new(),
            refused: 0,
            flushes: 0,
            durable: true,
        })))
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.borrow().bytes.clone()
    }

    fn writes(&self) -> Vec<(u64, u64)> {
        self.0.borrow().writes.clone()
    }

    fn reads(&self) -> Vec<(u64, u64)> {
        self.0.borrow().reads.clone()
    }
}

impl State {
    /// Les octets du transfert, ou un refus compté.
    fn range(&mut self, lba: u64, len: usize) -> Result<std::ops::Range<usize>, IoError> {
        let start = usize::try_from(lba)
            .ok()
            .and_then(|lba| lba.checked_mul(self.sector));
        let end = start.and_then(|start| start.checked_add(len));
        match (start, end) {
            (Some(start), Some(end))
                if len != 0
                    && len.is_multiple_of(self.sector)
                    && len <= WINDOW_MAX
                    && end <= self.bytes.len() =>
            {
                Ok(start..end)
            }
            _ => {
                self.refused += 1;
                Err(IoError)
            }
        }
    }
}

impl Sectors for Blocks {
    fn sector_bytes(&self) -> u32 {
        self.0.borrow().sector as u32
    }

    fn sectors(&self) -> u64 {
        let state = self.0.borrow();
        (state.bytes.len() / state.sector) as u64
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        let range = state.range(lba, buf.len())?;
        buf.copy_from_slice(&state.bytes[range]);
        let sectors = (buf.len() / state.sector) as u64;
        state.reads.push((lba, sectors));
        Ok(())
    }
}

impl SectorsMut for Blocks {
    fn writable(&self) -> bool {
        self.0.borrow().writable
    }

    fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        if !state.writable {
            state.refused += 1;
            return Err(IoError);
        }
        let range = state.range(lba, data.len())?;
        state.bytes[range].copy_from_slice(data);
        let sectors = (data.len() / state.sector) as u64;
        state.writes.push((lba, sectors));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        if !state.writable {
            state.refused += 1;
            return Err(IoError);
        }
        state.flushes += 1;
        Ok(())
    }

    fn durable(&self) -> bool {
        self.0.borrow().durable
    }
}

/// Une partition à poser dans la table : type, nom, premier secteur,
/// nombre de secteurs.
type Part<'a> = (&'a [u8; 16], &'a str, u64, u64);

const DISK_SECTORS: u64 = 16384;

/// Entrées de la table : 128 comme `sfdisk` ; sous Miri, huit, parce que
/// la somme CRC-32 (bit à bit) de 16 Kio d'entrées y prend près de 30 s,
/// une fois à la fabrication et une fois à chaque lecture de la table.
const ENTRIES: usize = if cfg!(miri) { 8 } else { 128 };

/// Disque de 8 Mio à secteurs de 512 octets, rempli de 0x77, avec une
/// table GPT de ces partitions.
fn disk(parts: &[Part<'_>]) -> Vec<u8> {
    gpt_disk(512, DISK_SECTORS, parts)
}

/// Disque de `total` secteurs de `sector` octets, rempli de 0x77, avec une
/// table GPT de ces partitions : en-tête au secteur 1, entrées au secteur
/// 2, zone utilisable juste après elles.
fn gpt_disk(sector: usize, total: u64, parts: &[Part<'_>]) -> Vec<u8> {
    let usable = 2 + (ENTRIES * 128).div_ceil(sector) as u64;
    let mut bytes = vec![0x77u8; total as usize * sector];
    bytes[..usable as usize * sector].fill(0);
    let entries = 2 * sector;
    for (i, (kind, name, first, count)) in parts.iter().enumerate() {
        let at = entries + i * 128;
        bytes[at..at + 16].copy_from_slice(*kind);
        bytes[at + 16..at + 32].fill(0xA0 + i as u8);
        bytes[at + 32..at + 40].copy_from_slice(&first.to_le_bytes());
        bytes[at + 40..at + 48].copy_from_slice(&(first + count - 1).to_le_bytes());
        for (j, unit) in name.encode_utf16().enumerate() {
            bytes[at + 56 + 2 * j..at + 58 + 2 * j].copy_from_slice(&unit.to_le_bytes());
        }
    }
    let table = crc32(&bytes[entries..entries + ENTRIES * 128]);
    let header = sector;
    bytes[header..header + 8].copy_from_slice(b"EFI PART");
    let fields: [(usize, u64, usize); 9] = [
        (8, 0x0001_0000, 4),
        (12, 92, 4),
        (24, 1, 8),
        (32, total - 1, 8),
        (40, usable, 8),
        (48, total - usable, 8),
        (72, 2, 8),
        (80, ENTRIES as u64, 4),
        (84, 128, 4),
    ];
    for (at, value, size) in fields {
        bytes[header + at..header + at + size].copy_from_slice(&value.to_le_bytes()[..size]);
    }
    bytes[header + 56..header + 72].fill(0xD1);
    bytes[header + 88..header + 92].copy_from_slice(&table.to_le_bytes());
    let sum = crc32(&bytes[header..header + 92]);
    bytes[header + 16..header + 20].copy_from_slice(&sum.to_le_bytes());
    bytes
}

/// Un volume Ardoise de `blocks` blocs, avec un fichier d'accueil.
fn ardoise_volume(blocks: u64) -> Vec<u8> {
    let mut device = MemDevice::new(blocks);
    let mut root = Dir::new();
    root.entries
        .insert(b"accueil.txt".to_vec(), Entry::File(b"bonjour".to_vec()));
    let options = BuildOptions {
        total_blocks: blocks,
        uuid: [9; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &root, &options).unwrap();
    let mut bytes = Vec::new();
    let mut block = [0u8; 4096];
    for index in 0..blocks {
        device.read_block(index, &mut block).unwrap();
        bytes.extend_from_slice(&block);
    }
    bytes
}

fn put(disk: &mut [u8], first_sector: u64, content: &[u8]) {
    let at = first_sector as usize * 512;
    disk[at..at + content.len()].copy_from_slice(content);
}

fn budget() -> Budget {
    Budget::new(1 << 20)
}

/// Le disque de référence : une partition Linux (2048, 2048 secteurs) et
/// une partition Ardoise formatée « silex » (4096, 8192 secteurs).
const SILEX: (u64, u64) = (4096, 8192);

fn reference() -> Vec<u8> {
    let mut bytes = disk(&[
        (&LINUX_FILESYSTEM, "linux", 2048, 2048),
        (&ARDOISE_VOLUME, "silex", SILEX.0, SILEX.1),
    ]);
    put(&mut bytes, SILEX.0, &ardoise_volume(SILEX.1 / 8));
    bytes
}

#[test]
fn an_area_reads_inside_its_bounds_and_nowhere_else() {
    let bytes: Vec<u8> = (0..64 * 512u32).map(|i| (i % 251) as u8).collect();
    let blocks = Blocks::new(bytes.clone(), 512, true);
    // Onze secteurs à partir du troisième : deux blocs, le second partiel.
    let area = Area::new(blocks.clone(), 3 * 512, 11 * 512).unwrap();
    assert_eq!((area.first_byte(), area.bytes()), (1536, 5632));
    assert_eq!(area.block_count(), 2);
    let mut block = [0xFFu8; 4096];
    area.read_block(0, &mut block).unwrap();
    assert_eq!(block[..], bytes[1536..5632]);
    area.read_block(1, &mut block).unwrap();
    assert_eq!(block[..1536], bytes[5632..7168]);
    assert!(block[1536..].iter().all(|&b| b == 0));
    assert_eq!(area.read_block(2, &mut block), Err(IoError));
    assert_eq!(area.read_block(u64::MAX, &mut block), Err(IoError));
    // Rien n'a été demandé au disque hors des secteurs 3 à 13.
    assert_eq!(blocks.reads(), [(3, 8), (11, 3)]);
    assert!(blocks.writes().is_empty());

    // Secteurs de 4 096 octets : un secteur par bloc.
    let wide = Blocks::new(bytes.clone(), 4096, true);
    let area = Area::new(wide.clone(), 4096, 2 * 4096).unwrap();
    assert_eq!(area.block_count(), 2);
    area.read_block(1, &mut block).unwrap();
    assert_eq!(block[..], bytes[8192..12288]);
    assert_eq!(wide.reads(), [(2, 1)]);
    // Le disque entier.
    let whole = Area::whole(Blocks::new(bytes.clone(), 512, true)).unwrap();
    assert_eq!((whole.first_byte(), whole.block_count()), (0, 8));
    whole.read_block(7, &mut block).unwrap();
    assert_eq!(block[..], bytes[7 * 4096..]);

    // Zones refusées : vide, à cheval sur un secteur, hors du disque.
    let refuse = |first: u64, len: u64| Area::new(blocks.clone(), first, len).err();
    let geometry = Some(DiskError::Geometry);
    assert_eq!(refuse(0, 0), geometry);
    assert_eq!(refuse(100, 512), geometry);
    assert_eq!(refuse(512, 700), geometry);
    assert_eq!(refuse(63 * 512, 2 * 512), geometry);
    assert_eq!(refuse(64 * 512, 512), geometry);
    assert_eq!(refuse(u64::MAX - 511, 512), geometry);
    assert!(refuse(63 * 512, 512).is_none());
    assert!(refuse(0, 64 * 512).is_none());
}

/// Disque dont la géométrie annoncée est fausse.
struct Liar(u32, u64);

impl Sectors for Liar {
    fn sector_bytes(&self) -> u32 {
        self.0
    }
    fn sectors(&self) -> u64 {
        self.1
    }
    fn read(&self, _: u64, _: &mut [u8]) -> Result<(), IoError> {
        panic!("un disque à la géométrie refusée n'est pas lu")
    }
}

#[test]
fn an_impossible_geometry_is_refused_before_any_read() {
    for (sector, sectors) in [
        (0, 8),
        (300, 8),
        (256, 8),
        (8192, 8),
        (512, 0),
        (512, u64::MAX),
        (4096, 1 << 51),
    ] {
        assert_eq!(
            Area::whole(Liar(sector, sectors)).err(),
            Some(DiskError::Geometry),
            "{sector} × {sectors}"
        );
        assert_eq!(
            Area::new(Liar(sector, sectors), 0, 4096).err(),
            Some(DiskError::Geometry),
            "{sector} × {sectors}"
        );
    }
    // Le plus grand disque permis : 2^63 octets moins un secteur.
    assert!(Area::new(Liar(4096, (1 << 51) - 1), 0, 4096).is_ok());
    // Secteurs d'une taille que le lecteur de table ne connaît pas.
    for sector in [1024, 2048] {
        assert_eq!(
            find(&Liar(sector, 1024), &LINUX_FILESYSTEM, None).err(),
            Some(DiskError::SectorSize)
        );
    }
}

#[test]
fn a_table_on_4096_byte_sectors_is_read() {
    // 64 secteurs de 4 096 octets ; la partition Linux du secteur 8 au 39.
    let bytes = gpt_disk(4096, 64, &[(&LINUX_FILESYSTEM, "linux", 8, 32)]);
    let blocks = Blocks::new(bytes, 4096, false);
    let found = find(&blocks, &LINUX_FILESYSTEM, Some("linux")).unwrap();
    assert_eq!((found.first_byte, found.bytes), (8 * 4096, 32 * 4096));
    let area = linux_area(blocks.clone(), None).unwrap();
    assert_eq!((area.first_byte(), area.block_count()), (8 * 4096, 32));
    // Lu, deux fois : l'en-tête, puis les entrées ; rien d'autre.
    let entries = (ENTRIES * 128).div_ceil(4096) as u64;
    assert_eq!(blocks.reads(), [(1, 1), (2, entries), (1, 1), (2, entries)]);
    assert!(blocks.writes().is_empty());
}

#[test]
fn a_partition_is_chosen_by_type_and_label_or_not_at_all() {
    let bytes = disk(&[
        (&LINUX_FILESYSTEM, "linux", 2048, 2048),
        (&ARDOISE_VOLUME, "silex", 4096, 4096),
        (&ARDOISE_VOLUME, "silex-2", 8192, 4096),
        (&LINUX_FILESYSTEM, "données", 12288, 2048),
    ]);
    let blocks = Blocks::new(bytes, 512, false);
    let first = |kind: &[u8; 16], label: Option<&str>| {
        find(&blocks, kind, label).map(|partition| partition.first_byte / 512)
    };
    assert_eq!(first(&LINUX_FILESYSTEM, Some("linux")), Ok(2048));
    assert_eq!(first(&LINUX_FILESYSTEM, Some("données")), Ok(12288));
    assert_eq!(first(&ARDOISE_VOLUME, Some("silex")), Ok(4096));
    assert_eq!(first(&ARDOISE_VOLUME, Some("silex-2")), Ok(8192));
    // Deux qui conviennent : aucune.
    assert_eq!(first(&ARDOISE_VOLUME, None), Err(DiskError::Ambiguous));
    assert_eq!(first(&LINUX_FILESYSTEM, None), Err(DiskError::Ambiguous));
    // Le nom entier, ni un début ni une suite, et du bon type.
    for label in ["sile", "silex-", "silex-22", "", "SILEX", "linux"] {
        assert_eq!(
            first(&ARDOISE_VOLUME, Some(label)),
            Err(DiskError::NoPartition),
            "{label:?}"
        );
    }
    assert_eq!(first(&[0x11; 16], None), Err(DiskError::NoPartition));
    // Un nom de 36 unités, le plus long qu'une entrée range.
    let long = "x".repeat(36);
    let bytes = disk(&[(&LINUX_FILESYSTEM, &long, 2048, 2048)]);
    let blocks = Blocks::new(bytes, 512, false);
    assert!(find(&blocks, &LINUX_FILESYSTEM, Some(&long)).is_ok());
    assert_eq!(
        find(&blocks, &LINUX_FILESYSTEM, Some(&"x".repeat(35))).err(),
        Some(DiskError::NoPartition)
    );
    assert_eq!(
        find(&blocks, &LINUX_FILESYSTEM, Some(&"x".repeat(37))).err(),
        Some(DiskError::NoPartition)
    );
    // Sans table, ou table abîmée : refus de la table.
    let blank = Blocks::new(vec![0u8; 1 << 20], 512, false);
    assert_eq!(
        find(&blank, &LINUX_FILESYSTEM, None).err(),
        Some(DiskError::Table(GptError::Signature))
    );
    let mut spoiled = disk(&[(&ARDOISE_VOLUME, "silex", SILEX.0, SILEX.1)]);
    spoiled[512 + 40] ^= 1;
    assert_eq!(
        find(&Blocks::new(spoiled, 512, false), &ARDOISE_VOLUME, None).err(),
        Some(DiskError::Table(GptError::Header))
    );
}

#[test]
fn ardoise_writes_inside_its_formatted_partition_and_nowhere_else() {
    let before = reference();
    let blocks = Blocks::new(before.clone(), 512, true);
    let partition = ardoise_partition(blocks.clone(), Some("silex")).unwrap();
    assert_eq!(partition.first_byte(), SILEX.0 * 512);
    assert_eq!(partition.block_count(), SILEX.1 / 8);
    // Choisir et vérifier n'écrit rien.
    assert!(blocks.writes().is_empty());

    let mut writer = FsWriter::mount(partition, WriteOptions::default()).unwrap();
    let (root, _) = writer.resolve(b"", &mut budget()).unwrap();
    let file = writer
        .create(root, b"notes.txt", ObjectKind::File, &mut budget())
        .unwrap();
    // Sous Miri, trois blocs suffisent.
    let len = if cfg!(miri) { 10_000 } else { 100_000 };
    let content: Vec<u8> = (0..len).map(|i: u32| (i % 253) as u8).collect();
    writer.write_at(file, 0, &content, &mut budget()).unwrap();
    writer.sync().unwrap();

    // Chaque écriture entendue par le disque est dans la partition : au
    // moins les blocs du fichier.
    let writes = blocks.writes();
    assert!(
        writes.len() > content.len() / 4096,
        "{} écritures",
        writes.len()
    );
    for (lba, sectors) in &writes {
        assert_eq!(*sectors, 8);
        assert!(
            *lba >= SILEX.0 && lba + sectors <= SILEX.0 + SILEX.1,
            "écriture au secteur {lba}"
        );
    }
    assert!(blocks.0.borrow().flushes > 0);
    assert_eq!(blocks.0.borrow().refused, 0);
    // Et pas un octet n'a changé ailleurs.
    let after = blocks.bytes();
    let (start, end) = (SILEX.0 as usize * 512, (SILEX.0 + SILEX.1) as usize * 512);
    assert!(after[..start] == before[..start]);
    assert!(after[end..] == before[end..]);
    assert!(after[start..end] != before[start..end]);

    // Le volume se relit du disque, par le même chemin.
    drop(writer);
    let again = Blocks::new(after, 512, false);
    let partition = find(&again, &ARDOISE_VOLUME, None).unwrap();
    let area = Area::new(again.clone(), partition.first_byte, partition.bytes).unwrap();
    let fs = Filesystem::mount(area).unwrap();
    let (id, kind) = fs.resolve(b"notes.txt", &mut budget()).unwrap();
    assert_eq!(kind, ObjectKind::File);
    let mut read = vec![0u8; content.len() + 1];
    let n = fs.read_at(id, 0, &mut read, &mut budget()).unwrap();
    assert!(read[..n] == content[..]);
    assert!(again.writes().is_empty());
}

#[test]
fn a_block_past_the_partition_never_reaches_the_disk() {
    // Partition de 8 195 secteurs : 1 024 blocs entiers et trois secteurs
    // qui ne font pas un bloc, donc jamais écrits.
    let mut bytes = disk(&[(&ARDOISE_VOLUME, "silex", 4096, 8195)]);
    put(&mut bytes, 4096, &ardoise_volume(1024));
    let blocks = Blocks::new(bytes.clone(), 512, true);
    let mut partition = ardoise_partition(blocks.clone(), None).unwrap();
    assert_eq!(partition.block_count(), 1024);
    let data = [0xEEu8; 4096];
    let mut read = [0u8; 4096];
    for index in [1024, 1025, 2048, u64::MAX / 8, u64::MAX] {
        assert_eq!(partition.write_block(index, &data), Err(IoError), "{index}");
        assert_eq!(partition.read_block(index, &mut read), Err(IoError));
    }
    assert!(blocks.writes().is_empty());
    assert_eq!(blocks.0.borrow().refused, 0);
    assert!(blocks.bytes() == bytes);
    // Le dernier bloc de la partition, lui, s'écrit, à sa place.
    partition.write_block(1023, &data).unwrap();
    assert_eq!(blocks.writes(), [(4096 + 1023 * 8, 8)]);
    partition.read_block(1023, &mut read).unwrap();
    assert_eq!(read, data);
    partition.flush().unwrap();
    assert!(partition.durable());
    let disk = partition.into_disk();
    assert_eq!(disk.0.borrow().flushes, 1);
    // Un disque qui dit ne pas tenir ses écritures : la partition le
    // répète, et l'écrivain, monté sans permission de s'en passer, n'écrit
    // pas.
    disk.0.borrow_mut().durable = false;
    let heard = disk.writes().len();
    let partition = ardoise_partition(disk.clone(), None).unwrap();
    assert!(!partition.durable());
    let mut writer = FsWriter::mount(partition, WriteOptions::default()).unwrap();
    let (root, _) = writer.resolve(b"", &mut budget()).unwrap();
    assert!(
        writer
            .create(root, b"a", ObjectKind::File, &mut budget())
            .is_err()
    );
    assert_eq!(disk.writes().len(), heard);
}

#[test]
fn what_is_not_a_formatted_ardoise_partition_is_never_written() {
    let volume = ardoise_volume(1024);
    let refusal = |bytes: Vec<u8>, writable: bool, label: Option<&str>| {
        let blocks = Blocks::new(bytes.clone(), 512, writable);
        let result = ardoise_partition(blocks.clone(), label).map(|_| ());
        // Quel que soit le verdict, le disque n'a entendu aucune écriture.
        assert!(blocks.writes().is_empty());
        assert_eq!(blocks.0.borrow().refused, 0);
        assert!(blocks.bytes() == bytes);
        result
    };
    // Le disque de référence, fait une fois : il porte ce même volume.
    let mut sound = disk(&[
        (&LINUX_FILESYSTEM, "linux", 2048, 2048),
        (&ARDOISE_VOLUME, "silex", SILEX.0, SILEX.1),
    ]);
    put(&mut sound, SILEX.0, &volume);
    assert_eq!(refusal(sound.clone(), true, Some("silex")), Ok(()));
    assert_eq!(refusal(sound.clone(), true, None), Ok(()));
    // Le pilote ne laisse pas écrire.
    assert_eq!(refusal(sound, false, None), Err(DiskError::ReadOnly));
    // Du bon type, mais vide, ou portant autre chose.
    let blank = disk(&[(&ARDOISE_VOLUME, "silex", 4096, 8192)]);
    assert_eq!(
        refusal(blank.clone(), true, None),
        Err(DiskError::NotArdoise)
    );
    let mut zeroed = blank.clone();
    put(&mut zeroed, 4096, &vec![0u8; 8192 * 512]);
    assert_eq!(refusal(zeroed, true, None), Err(DiskError::NotArdoise));
    // Un volume Ardoise valide dans une partition d'un autre type.
    let mut foreign = disk(&[(&LINUX_FILESYSTEM, "silex", 4096, 8192)]);
    put(&mut foreign, 4096, &volume);
    assert_eq!(
        refusal(foreign, true, Some("silex")),
        Err(DiskError::NoPartition)
    );
    // Un volume plus grand que sa partition (table rétrécie après coup).
    let mut shrunk = disk(&[(&ARDOISE_VOLUME, "silex", 4096, 8184)]);
    put(&mut shrunk, 4096, &volume);
    assert_eq!(refusal(shrunk, true, None), Err(DiskError::NotArdoise));
    // Un volume posé un secteur trop loin.
    let mut shifted = blank.clone();
    put(&mut shifted, 4097, &volume[..volume.len() - 512]);
    assert_eq!(refusal(shifted, true, None), Err(DiskError::NotArdoise));
    // Deux partitions Ardoise formatées : l'étiquette tranche, sinon rien.
    let mut two = disk(&[
        (&ARDOISE_VOLUME, "silex", 2048, 4096),
        (&ARDOISE_VOLUME, "essai", 8192, 4096),
    ]);
    let half = ardoise_volume(512);
    put(&mut two, 2048, &half);
    put(&mut two, 8192, &half);
    assert_eq!(refusal(two.clone(), true, None), Err(DiskError::Ambiguous));
    assert_eq!(refusal(two.clone(), true, Some("essai")), Ok(()));
    assert_eq!(
        refusal(two, true, Some("autre")),
        Err(DiskError::NoPartition)
    );
    // Sans table : rien.
    assert_eq!(
        refusal(vec![0u8; 1 << 20], true, None),
        Err(DiskError::Table(GptError::Signature))
    );
}

#[test]
#[cfg_attr(miri, ignore = "image faite par mke2fs : hors de portée de Miri")]
fn ext4_is_read_from_a_disk_that_never_hears_a_write() {
    // L'image est fabriquée à la demande, comme pour `ardoise-ext4`.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("target/ext4-images");
    if !dir.join("pret").exists() {
        let made = std::process::Command::new(root.join("scripts/images-ext4.sh"))
            .arg(&dir)
            .output()
            .expect("scripts/images-ext4.sh (e2fsprogs, python3) est nécessaire à cet essai");
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
    }
    let bytes = std::fs::read(dir.join("disque/disque.img")).unwrap();
    // Le pire cas : un pilote qui laisserait écrire.
    let blocks = Blocks::new(bytes.clone(), 512, true);
    assert_eq!(
        linux_area(blocks.clone(), Some("autre")).err(),
        Some(DiskError::NoPartition)
    );
    let area = linux_area(blocks.clone(), Some("linux")).unwrap();
    assert_eq!(area.first_byte(), 1 << 20);
    let size = area.bytes();
    let fs = ardoise_ext4::Ext4::mount(area, 0, size).unwrap();
    let mut work = budget();
    let root = fs.inode(ardoise_ext4::ROOT_INODE, &mut work).unwrap();
    let ino = fs.lookup(&root, b"bonjour.txt", &mut work).unwrap();
    let file = fs.inode(ino, &mut work).unwrap();
    let mut content = [0u8; 64];
    let n = fs.read_at(&file, 0, &mut content, &mut work).unwrap();
    assert_eq!(&content[..n], b"bonjour ext4\n");
    // Pas une écriture, pas un refus, pas un octet changé ; et rien de lu
    // hors de la table et de la partition.
    assert!(blocks.writes().is_empty());
    assert_eq!(blocks.0.borrow().refused, 0);
    assert!(blocks.bytes() == bytes);
    let end = 2048 + 6016;
    for (lba, sectors) in blocks.reads() {
        assert!(lba + sectors <= end, "lecture au secteur {lba}");
    }
}
