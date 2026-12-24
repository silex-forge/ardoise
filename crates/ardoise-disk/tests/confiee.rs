//! La partition confiée : vierge, on la formate ; volume Ardoise, on la
//! monte ; autre chose, on refuse sans rien écrire.
//!
//! Le faux relais sert **une** partition, en secteurs relatifs, comme le
//! fera celui du pilote : il compte chaque écriture, et une demande hors
//! de `[0, taille[` est une erreur du simulateur, qui fait échouer l'essai.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    missing_docs
)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildError, Dir, EntropySource, Entry, Error, FsWriter,
    IoError, RandomError, WriteOptions,
};
use ardoise_disk::{
    ArdoisePartition, ClaimError, Content, DiskError, FOREIGN, Fresh, Origin, Sectors, SectorsMut,
    claim, examine, granted,
};
use ardoise_format::ObjectKind;
use ardoise_format::crc32c::crc32c;

const BLOCK: usize = 4096;
/// Blocs de la partition d'essai.
const BLOCKS: usize = 80;

#[derive(Debug)]
struct State {
    bytes: Vec<u8>,
    sector: usize,
    writable: bool,
    durable: bool,
    /// Écritures servies : premier secteur, nombre.
    writes: Vec<(u64, u64)>,
    /// Secteurs écrits, un à un.
    written: u64,
    /// Écritures et vidages refusés.
    refused: u64,
    flushes: u64,
    /// Secteurs encore écrits avant la coupure de courant.
    left: Option<u64>,
    /// Bloc de 4 096 octets qui ne se lit pas.
    unreadable: Option<usize>,
}

/// Le faux relais ; chaque double désigne la même partition.
#[derive(Clone, Debug)]
struct Relay(Rc<RefCell<State>>);

impl Relay {
    fn with_sectors(bytes: Vec<u8>, sector: usize) -> Self {
        assert_eq!(bytes.len() % sector, 0);
        Self(Rc::new(RefCell::new(State {
            bytes,
            sector,
            writable: true,
            durable: true,
            writes: Vec::new(),
            written: 0,
            refused: 0,
            flushes: 0,
            left: None,
            unreadable: None,
        })))
    }

    fn new(bytes: Vec<u8>) -> Self {
        Self::with_sectors(bytes, 512)
    }

    fn set(self, change: impl FnOnce(&mut State)) -> Self {
        change(&mut self.0.borrow_mut());
        self
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.borrow().bytes.clone()
    }

    fn writes(&self) -> usize {
        self.0.borrow().writes.len()
    }

    fn written(&self) -> u64 {
        self.0.borrow().written
    }

    fn flushes(&self) -> u64 {
        self.0.borrow().flushes
    }

    /// Rien n'a été écrit, ni même demandé.
    fn untouched(&self, before: &[u8]) {
        let state = self.0.borrow();
        assert!(state.writes.is_empty(), "écritures : {:?}", state.writes);
        assert_eq!(state.written, 0);
        assert_eq!(state.refused, 0);
        assert_eq!(state.flushes, 0);
        assert!(state.bytes == before);
    }
}

impl State {
    /// Les octets du transfert. Hors de la partition : erreur du
    /// simulateur, l'essai échoue.
    fn range(&self, what: &str, lba: u64, len: usize) -> std::ops::Range<usize> {
        assert!(
            len != 0 && len.is_multiple_of(self.sector),
            "{what} de {len} octets"
        );
        let start = usize::try_from(lba)
            .unwrap()
            .checked_mul(self.sector)
            .unwrap();
        let end = start.checked_add(len).unwrap();
        assert!(
            end <= self.bytes.len(),
            "{what} hors de la partition : secteur {lba}, {len} octets"
        );
        start..end
    }
}

impl Sectors for Relay {
    fn sector_bytes(&self) -> u32 {
        self.0.borrow().sector as u32
    }

    fn sectors(&self) -> u64 {
        let state = self.0.borrow();
        (state.bytes.len() / state.sector) as u64
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), IoError> {
        let state = self.0.borrow();
        let range = state.range("lecture", lba, buf.len());
        if let Some(bad) = state.unreadable
            && range.start < (bad + 1) * BLOCK
            && bad * BLOCK < range.end
        {
            return Err(IoError);
        }
        buf.copy_from_slice(&state.bytes[range]);
        Ok(())
    }
}

impl SectorsMut for Relay {
    fn writable(&self) -> bool {
        self.0.borrow().writable
    }

    fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        let range = state.range("écriture", lba, data.len());
        if !state.writable {
            state.refused += 1;
            return Err(IoError);
        }
        let sector = state.sector;
        // Secteur par secteur : la coupure peut tomber au milieu d'un bloc.
        for (at, piece) in range.step_by(sector).zip(data.chunks(sector)) {
            if let Some(left) = state.left.as_mut() {
                if *left == 0 {
                    return Err(IoError);
                }
                *left -= 1;
            }
            state.bytes[at..at + sector].copy_from_slice(piece);
            state.written += 1;
        }
        state.writes.push((lba, (data.len() / sector) as u64));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), IoError> {
        let mut state = self.0.borrow_mut();
        if !state.writable || state.left == Some(0) {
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

fn budget() -> Budget {
    Budget::new(1 << 20)
}

fn welcome() -> Dir {
    let mut root = Dir::new();
    root.entries
        .insert(b"accueil.txt".to_vec(), Entry::File(b"bonjour".to_vec()));
    root
}

const UUID: [u8; 16] = [0x27; 16];

type Writer = FsWriter<ArdoisePartition<Relay>>;

/// La décision, comme le service la prendra.
fn decide_with(relay: &Relay, opts: WriteOptions) -> Result<(Writer, Origin), ClaimError> {
    let root = welcome();
    let fresh = Fresh {
        root: &root,
        uuid: UUID,
        time: 7,
    };
    claim(granted(relay.clone()).unwrap(), &fresh, opts)
}

fn decide(relay: &Relay) -> Result<(Writer, Origin), ClaimError> {
    decide_with(relay, WriteOptions::default())
}

fn refusal(relay: &Relay) -> ClaimError {
    match decide(relay) {
        Ok((_, origin)) => panic!("pas de refus : {origin:?}"),
        Err(e) => e,
    }
}

fn content(relay: &Relay) -> Result<Content, ClaimError> {
    examine(&granted(relay.clone()).unwrap())
}

fn read<D: BlockDeviceMut>(writer: &FsWriter<D>, path: &[u8]) -> Vec<u8> {
    let (id, kind) = writer.resolve(path, &mut budget()).unwrap();
    assert_eq!(kind, ObjectKind::File);
    let mut buf = vec![0u8; 1 << 16];
    let n = writer.read_at(id, 0, &mut buf, &mut budget()).unwrap();
    buf.truncate(n);
    buf
}

fn zeros() -> Vec<u8> {
    vec![0u8; BLOCKS * BLOCK]
}

/// Les restes d'une ancienne vie, sans signature : des octets quelconques.
fn residue() -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut bytes = Vec::with_capacity(BLOCKS * BLOCK);
    while bytes.len() < BLOCKS * BLOCK {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    bytes
}

/// Les partitions vierges à essayer : nulle, et pleine de restes. Sous
/// Miri, où chaque octet coûte, les essais les plus longs ne gardent que
/// la première.
fn blanks(long: bool) -> Vec<Vec<u8>> {
    if long && cfg!(miri) {
        vec![zeros()]
    } else {
        vec![zeros(), residue()]
    }
}

/// Une partition formatée par la décision elle-même.
fn formatted() -> Vec<u8> {
    let relay = Relay::new(zeros());
    let (_, origin) = decide(&relay).unwrap();
    assert_eq!(origin, Origin::Formatted);
    relay.bytes()
}

/// Refait la somme d'un superbloc retouché.
fn reseal(block: &mut [u8]) {
    let sum = crc32c(&block[..BLOCK - 8]);
    block[BLOCK - 8..].copy_from_slice(&u64::from(sum).to_le_bytes());
}

const PRIMARY: usize = BLOCK;
const MIRROR: usize = (BLOCKS - 1) * BLOCK;

#[test]
fn a_blank_partition_is_formatted_then_mounted_and_keeps_its_files() {
    for before in blanks(true) {
        let relay = Relay::new(before.clone());
        assert_eq!(content(&relay), Ok(Content::Blank));
        relay.untouched(&before);

        let (mut writer, origin) = decide(&relay).unwrap();
        assert_eq!(origin, Origin::Formatted);
        assert!(!writer.read_only());
        assert_eq!(writer.committed().superblock().uuid, UUID);
        assert_eq!(writer.committed().superblock().total_blocks, BLOCKS as u64);
        assert_eq!(read(&writer, b"accueil.txt"), b"bonjour");
        assert!(relay.writes() > 2);
        assert!(relay.flushes() > 0);
        let after_format = relay.writes();

        // Le volume s'écrit, et l'écriture est rendue durable.
        let (root, _) = writer.resolve(b"", &mut budget()).unwrap();
        let file = writer
            .create(root, b"notes.txt", ObjectKind::File, &mut budget())
            .unwrap();
        // Sous Miri, un peu plus d'un bloc suffit.
        let len = if cfg!(miri) { 5_000 } else { 20_000 };
        let text: Vec<u8> = (0..len).map(|i: u32| (i % 251) as u8).collect();
        writer.write_at(file, 0, &text, &mut budget()).unwrap();
        writer.sync().unwrap();
        assert!(relay.writes() > after_format);
        drop(writer);

        // Extinction, redémarrage : la partition se monte, rien n'est
        // reformaté, pas une écriture.
        let image = relay.bytes();
        let again = Relay::new(image.clone());
        assert_eq!(content(&again), Ok(Content::Ardoise));
        let (writer, origin) = decide(&again).unwrap();
        assert_eq!(origin, Origin::Mounted);
        again.untouched(&image);
        assert!(!writer.read_only());
        assert_eq!(read(&writer, b"accueil.txt"), b"bonjour");
        assert_eq!(read(&writer, b"notes.txt"), text);
    }
}

/// Les signatures reconnues, écrites ici à la main : nom, octet, marque.
fn foreign() -> Vec<(&'static str, usize, &'static [u8])> {
    vec![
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
    ]
}

#[test]
fn every_recognised_signature_is_refused_and_nothing_is_written() {
    let list = foreign();
    assert_eq!(list.len(), FOREIGN.len());
    // Sous Miri, une signature sur trois : chaque partition essayée y coûte.
    let step = if cfg!(miri) { 3 } else { 1 };
    for (name, at, mark) in list.into_iter().step_by(step) {
        for mut before in blanks(true) {
            before[at..at + mark.len()].copy_from_slice(mark);
            let relay = Relay::new(before.clone());
            assert_eq!(content(&relay), Ok(Content::Foreign(name)), "{name} à {at}");
            assert_eq!(refusal(&relay), ClaimError::Foreign(name), "{name} à {at}");
            relay.untouched(&before);
        }
        // La marque à un octet près n'en est pas une.
        let mut near = zeros();
        near[at + 1..at + 1 + mark.len()].copy_from_slice(mark);
        let relay = Relay::new(near);
        assert_eq!(content(&relay), Ok(Content::Blank), "{name} à {at} + 1");
    }
}

#[test]
fn a_damaged_ardoise_volume_is_refused_never_formatted_again() {
    let sound = formatted();

    // Une seule copie abîmée : l'autre monte le volume.
    for at in [PRIMARY + 200, MIRROR + 200] {
        let mut image = sound.clone();
        image[at] ^= 1;
        let relay = Relay::new(image.clone());
        let (writer, origin) = decide(&relay).unwrap();
        assert_eq!(origin, Origin::Mounted);
        assert_eq!(read(&writer, b"accueil.txt"), b"bonjour");
        relay.untouched(&image);
    }

    // Les deux copies abîmées : la marque d'Ardoise y est encore, on
    // refuse ; reformater perdrait ce que le volume portait.
    let mut image = sound.clone();
    image[PRIMARY + 200] ^= 1;
    image[MIRROR + 200] ^= 1;
    let relay = Relay::new(image.clone());
    assert_eq!(
        content(&relay),
        Ok(Content::Broken(Error::NoValidSuperblock))
    );
    assert_eq!(
        refusal(&relay),
        ClaimError::Broken(Error::NoValidSuperblock)
    );
    relay.untouched(&image);

    // Une version que ce code ne connaît pas.
    let mut image = sound.clone();
    for at in [PRIMARY, MIRROR] {
        image[at + 8] = 3;
        reseal(&mut image[at..at + BLOCK]);
    }
    let relay = Relay::new(image.clone());
    assert_eq!(refusal(&relay), ClaimError::Broken(Error::Unsupported));
    relay.untouched(&image);

    // Superblocs intacts, arbre abîmé : la table des objets ne se lit
    // plus. Le volume est reconnu, et son montage refusé.
    let mut image = sound.clone();
    let table = u64::from_le_bytes(image[PRIMARY + 64..PRIMARY + 72].try_into().unwrap()) as usize;
    image[table * BLOCK + 100] ^= 1;
    let relay = Relay::new(image.clone());
    assert_eq!(content(&relay), Ok(Content::Ardoise));
    assert!(matches!(
        refusal(&relay),
        ClaimError::Mount(Error::Corrupted { .. })
    ));
    relay.untouched(&image);
}

#[test]
fn only_a_format_cut_while_writing_its_first_superblock_is_taken_up_again() {
    let sound = formatted();
    // Ce qu'une coupure laisse du premier superbloc : ses premiers
    // secteurs, la suite jamais écrite. Le miroir n'existe pas encore.
    let torn = |sectors: usize, rest: u8| {
        let mut image = sound.clone();
        image[PRIMARY + sectors * 512..PRIMARY + BLOCK].fill(rest);
        image[MIRROR..MIRROR + BLOCK].fill(rest);
        image
    };
    let cases: Vec<(usize, u8)> = if cfg!(miri) {
        vec![(1, 0x5A), (7, 0)]
    } else {
        (1..8).flat_map(|n| [(n, 0), (n, 0x5A)]).collect()
    };
    for (sectors, rest) in cases {
        let image = torn(sectors, rest);
        let relay = Relay::new(image.clone());
        assert_eq!(
            content(&relay),
            Ok(Content::Unfinished),
            "{sectors} secteurs"
        );
        relay.untouched(&image);
        let (writer, origin) = decide(&relay).unwrap();
        assert_eq!(origin, Origin::Formatted);
        assert_eq!(read(&writer, b"accueil.txt"), b"bonjour");
    }

    let broken = |image: Vec<u8>, why: &str| {
        let relay = Relay::new(image.clone());
        assert!(
            matches!(content(&relay), Ok(Content::Broken(_))),
            "{why} : {:?}",
            content(&relay)
        );
        assert!(matches!(refusal(&relay), ClaimError::Broken(_)), "{why}");
        relay.untouched(&image);
    };

    // Le miroir porte encore la marque : le volume a existé en entier.
    let mut image = torn(4, 0);
    image[MIRROR..MIRROR + BLOCK].copy_from_slice(&sound[MIRROR..MIRROR + BLOCK]);
    image[MIRROR + 200] ^= 1;
    broken(image, "miroir abîmé");

    // Une génération d'après le formatage : des écritures ont été validées.
    let mut image = torn(4, 0);
    image[PRIMARY + 40..PRIMARY + 48].copy_from_slice(&3u64.to_le_bytes());
    broken(image, "génération 3");

    // La marque dans une autre case que celle du formatage.
    for at in [0, (BLOCKS - 2) * BLOCK] {
        let mut image = torn(4, 0);
        image.copy_within(PRIMARY..PRIMARY + BLOCK, at);
        broken(image.clone(), "marque en double");
        image[PRIMARY..PRIMARY + BLOCK].fill(0);
        broken(image, "marque ailleurs");
    }

    // Un superbloc entier, somme juste, mais refusé pour une autre raison
    // (volume plus grand que la partition) : ce n'est pas une coupure.
    let mut image = torn(4, 0);
    image[PRIMARY..PRIMARY + BLOCK].copy_from_slice(&sound[PRIMARY..PRIMARY + BLOCK]);
    image[PRIMARY + 32..PRIMARY + 40].copy_from_slice(&(BLOCKS as u64 + 1).to_le_bytes());
    reseal(&mut image[PRIMARY..PRIMARY + BLOCK]);
    broken(image, "volume plus grand que la partition");
}

#[test]
fn a_power_cut_at_any_sector_of_the_format_never_locks_the_partition() {
    for before in blanks(true) {
        let whole = Relay::new(before.clone());
        decide(&whole).unwrap();
        let sectors = whole.written();
        assert!(sectors > 24, "{sectors} secteurs");

        // Sous Miri, quelques coupures et les trois qui bornent le premier
        // superbloc (avant, pendant, juste après) ; sinon chaque secteur.
        let mut cuts: Vec<u64> = if cfg!(miri) {
            let mut cuts: Vec<u64> = (0..sectors).step_by(97).collect();
            cuts.extend([sectors - 17, sectors - 9, sectors - 8]);
            cuts
        } else {
            (0..sectors).collect()
        };
        cuts.sort_unstable();
        cuts.dedup();
        for cut in cuts {
            let relay = Relay::new(before.clone()).set(|s| s.left = Some(cut));
            assert_eq!(
                decide(&relay).map(|(_, origin)| origin),
                Err(ClaimError::Build(BuildError::Io)),
                "coupure après {cut} secteurs"
            );
            assert_eq!(relay.written(), cut);

            // Redémarrage : le volume est là dès que son premier superbloc
            // est entier (les huit derniers secteurs sont le miroir) ;
            // avant, le formatage est repris.
            let again = Relay::new(relay.bytes());
            let (writer, origin) = decide(&again).unwrap();
            let expected = if cut >= sectors - 8 {
                Origin::Mounted
            } else {
                Origin::Formatted
            };
            assert_eq!(origin, expected, "coupure après {cut} secteurs");
            assert_eq!(read(&writer, b"accueil.txt"), b"bonjour");
        }
    }
}

#[test]
fn a_partition_that_does_not_keep_its_writes_is_not_formatted() {
    let before = zeros();
    let relay = Relay::new(before.clone()).set(|s| s.durable = false);
    assert_eq!(refusal(&relay), ClaimError::Volatile);
    relay.untouched(&before);

    // Sauf décision explicite.
    let opts = WriteOptions {
        allow_volatile: true,
        ..WriteOptions::default()
    };
    let (writer, origin) = decide_with(&relay, opts).unwrap();
    assert_eq!(origin, Origin::Formatted);
    assert!(!writer.read_only());
    drop(writer);

    // Un volume déjà là se monte, en lecture seule.
    let image = relay.bytes();
    let again = Relay::new(image.clone()).set(|s| s.durable = false);
    let (writer, origin) = decide(&again).unwrap();
    assert_eq!(origin, Origin::Mounted);
    assert!(writer.read_only());
    again.untouched(&image);
}

#[test]
fn a_block_that_cannot_be_read_is_never_taken_for_blank() {
    // Chaque bloc que la décision regarde.
    for bad in [0, 1, 8, 16, BLOCKS - 2, BLOCKS - 1] {
        for before in blanks(true) {
            let relay = Relay::new(before.clone()).set(|s| s.unreadable = Some(bad));
            assert_eq!(content(&relay), Err(ClaimError::Io), "bloc {bad}");
            assert_eq!(refusal(&relay), ClaimError::Io, "bloc {bad}");
            relay.untouched(&before);
        }
    }
    // Avant de dire vierge, elle regarde **chaque** bloc (constat A8) : un
    // bloc illisible au milieu empêche aussi de formater.
    let before = zeros();
    let relay = Relay::new(before.clone()).set(|s| s.unreadable = Some(40));
    assert_eq!(content(&relay), Err(ClaimError::Io));
    assert_eq!(refusal(&relay), ClaimError::Io);
    relay.untouched(&before);
}

#[test]
fn a_partition_too_small_for_a_volume_is_refused() {
    let before = vec![0u8; 63 * BLOCK];
    let relay = Relay::new(before.clone());
    assert_eq!(content(&relay), Err(ClaimError::TooSmall));
    assert_eq!(refusal(&relay), ClaimError::TooSmall);
    relay.untouched(&before);

    let relay = Relay::new(vec![0u8; 64 * BLOCK]);
    let (writer, origin) = decide(&relay).unwrap();
    assert_eq!(origin, Origin::Formatted);
    assert_eq!(writer.committed().superblock().total_blocks, 64);
}

#[test]
fn the_granted_partition_is_whole_blocks_of_a_writable_relay() {
    // Un relais en lecture seule ne donne pas de partition à écrire.
    let relay = Relay::new(zeros()).set(|s| s.writable = false);
    assert_eq!(granted(relay.clone()).err(), Some(DiskError::ReadOnly));
    relay.untouched(&zeros());

    // Une partition qui ne finit pas sur un bloc : ses derniers secteurs
    // ne sont jamais écrits.
    let mut before = zeros();
    before.extend_from_slice(&[0x77; 3 * 512]);
    let relay = Relay::new(before.clone());
    let mut partition = granted(relay.clone()).unwrap();
    assert_eq!(partition.first_byte(), 0);
    assert_eq!(partition.block_count(), BLOCKS as u64);
    let block = [0xC3u8; BLOCK];
    // Le dernier bloc entier s'écrit ; le suivant est refusé avant le
    // relais, qui n'entend rien.
    partition.write_block(BLOCKS as u64 - 1, &block).unwrap();
    assert_eq!(relay.writes(), 1);
    assert_eq!(partition.write_block(BLOCKS as u64, &block), Err(IoError));
    assert_eq!(partition.write_block(u64::MAX, &block), Err(IoError));
    assert_eq!(relay.writes(), 1);
    let mut back = [0u8; BLOCK];
    assert_eq!(partition.read_block(BLOCKS as u64, &mut back), Err(IoError));
    let after = relay.bytes();
    assert!(after[(BLOCKS - 1) * BLOCK..BLOCKS * BLOCK] == block);
    assert!(after[BLOCKS * BLOCK..] == [0x77; 3 * 512]);
    assert!(after[..(BLOCKS - 1) * BLOCK] == before[..(BLOCKS - 1) * BLOCK]);

    // Et la décision y tient : formatée, puis montée, queue intacte.
    let relay = Relay::new(before.clone());
    let (writer, origin) = decide(&relay).unwrap();
    assert_eq!(origin, Origin::Formatted);
    assert_eq!(writer.committed().superblock().total_blocks, BLOCKS as u64);
    assert!(relay.bytes()[BLOCKS * BLOCK..] == [0x77; 3 * 512]);
    let again = Relay::new(relay.bytes());
    assert_eq!(decide(&again).unwrap().1, Origin::Mounted);

    // Secteurs de 4 096 octets : un secteur par bloc.
    let relay = Relay::with_sectors(zeros(), 4096);
    let (writer, origin) = decide(&relay).unwrap();
    assert_eq!(origin, Origin::Formatted);
    assert_eq!(read(&writer, b"accueil.txt"), b"bonjour");
    assert_eq!(relay.0.borrow().writes.iter().map(|w| w.1).max(), Some(1));
}

#[test]
#[should_panic(expected = "écriture hors de la partition")]
fn the_simulator_fails_the_test_on_a_write_past_the_partition() {
    let mut relay = Relay::new(zeros());
    let _ = relay.write((BLOCKS * 8) as u64 - 1, &[0u8; 1024]);
}

#[test]
#[should_panic(expected = "lecture hors de la partition")]
fn the_simulator_fails_the_test_on_a_read_past_the_partition() {
    let relay = Relay::new(zeros());
    let _ = relay.read((BLOCKS * 8) as u64, &mut [0u8; 512]);
}

/// Constat A8 de l'audit du 2026-12-24 : la partition a été agrandie après
/// le formatage (le volume reste valide), puis ses deux premiers blocs ont
/// été perdus. Ses miroirs, à la fin du **volume**, sont intacts ; aux
/// quatre places de la **partition** il n'y a plus aucune marque. Elle
/// n'est pas vierge pour autant : rien n'est écrit par-dessus.
#[test]
fn a_volume_smaller_than_its_partition_that_lost_its_first_blocks_is_not_blank() {
    // Sous Miri, un seul reste et une rallonge courte : chaque bloc de la
    // partition est lu, ce qui s'y paie cher.
    let (tails, grown) = if cfg!(miri) {
        (vec![residue()], 8)
    } else {
        (vec![zeros(), residue()], 200)
    };
    for tail in tails {
        let mut bytes = formatted();
        bytes.extend(tail.iter().cycle().take(grown * BLOCK));
        // Agrandi et entier, il se monte.
        assert_eq!(content(&Relay::new(bytes.clone())), Ok(Content::Ardoise));
        bytes[..2 * BLOCK].fill(0);
        let relay = Relay::new(bytes.clone());
        assert!(
            matches!(content(&relay), Ok(Content::Broken(_))),
            "{:?}",
            content(&relay)
        );
        assert!(matches!(refusal(&relay), ClaimError::Broken(_)));
        relay.untouched(&bytes);
    }
}

/// La marque d'Ardoise n'importe où dans la partition, au début d'un bloc,
/// suffit à ne pas la dire vierge : c'est peut-être le miroir d'un volume
/// plus petit qu'elle.
#[test]
fn the_mark_at_the_start_of_any_block_keeps_a_partition_from_being_blank() {
    for at in [2, 17, BLOCKS / 2, BLOCKS - 3] {
        let mut bytes = zeros();
        bytes[at * BLOCK..at * BLOCK + 8].copy_from_slice(b"ARDOISE\0");
        let relay = Relay::new(bytes.clone());
        assert!(
            matches!(content(&relay), Ok(Content::Broken(_))),
            "bloc {at}"
        );
        relay.untouched(&bytes);
        // Ailleurs qu'en tête de secteur, ce ne sont que des octets.
        let mut bytes = zeros();
        bytes[at * BLOCK + 8..at * BLOCK + 16].copy_from_slice(b"ARDOISE\0");
        assert_eq!(content(&Relay::new(bytes)), Ok(Content::Blank), "bloc {at}");
    }
}

/// Relecture de la 0.22.0, m2 : un volume décalé d'un nombre de secteurs
/// qui n'est pas un multiple du bloc (une partition refaite un peu plus
/// tôt ou plus tard) n'a plus aucune marque en tête de bloc. Il n'est pas
/// vierge pour autant : la marque est cherchée en tête de chaque secteur.
#[test]
fn a_volume_shifted_by_whole_sectors_is_not_blank() {
    let volume = formatted();
    let shifts: &[usize] = if cfg!(miri) {
        &[1, 7]
    } else {
        &[1, 2, 3, 4, 5, 6, 7]
    };
    for &sectors in shifts {
        let mut bytes = vec![0u8; sectors * 512];
        bytes.extend(&volume);
        bytes.resize((BLOCKS + 1) * BLOCK, 0);
        let relay = Relay::new(bytes.clone());
        assert!(
            matches!(content(&relay), Ok(Content::Broken(_))),
            "décalé de {sectors} secteurs : {:?}",
            content(&relay)
        );
        assert!(matches!(refusal(&relay), ClaimError::Broken(_)));
        relay.untouched(&bytes);
    }
    // La marque en tête d'un secteur d'un bloc quelconque, des quatre
    // places aussi (hors de leur premier secteur, où elle a son sens).
    for (block, sector) in [(0, 1), (1, 7), (17, 3), (BLOCKS - 1, 4)] {
        let mut bytes = zeros();
        let at = block * BLOCK + sector * 512;
        bytes[at..at + 8].copy_from_slice(b"ARDOISE\0");
        assert!(
            matches!(content(&Relay::new(bytes)), Ok(Content::Broken(_))),
            "bloc {block}, secteur {sector}"
        );
    }
}

/// Périphérique en blocs sur des octets, qui compte ses lectures et peut
/// en refuser une.
struct Counting {
    bytes: Vec<u8>,
    reads: Cell<u64>,
    unreadable: Option<u64>,
}

impl BlockDevice for Counting {
    fn block_count(&self) -> u64 {
        (self.bytes.len() / BLOCK) as u64
    }
    fn read_block(&self, index: u64, buf: &mut [u8; BLOCK]) -> Result<(), IoError> {
        self.reads.set(self.reads.get() + 1);
        if self.unreadable == Some(index) {
            return Err(IoError);
        }
        buf.copy_from_slice(&self.bytes[index as usize * BLOCK..][..BLOCK]);
        Ok(())
    }
}

impl BlockDeviceMut for Counting {
    fn write_block(&mut self, index: u64, data: &[u8; BLOCK]) -> Result<(), IoError> {
        self.bytes[index as usize * BLOCK..][..BLOCK].copy_from_slice(data);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

fn counting(bytes: Vec<u8>) -> Counting {
    Counting {
        bytes,
        reads: Cell::new(0),
        unreadable: None,
    }
}

/// Relecture de la 0.22.0, M3 et m1 : la partition d'un autre système est
/// reconnue en quelques lectures, à chaque démarrage, quelle que soit sa
/// taille — jamais lue en entier. Un bloc illisible en son milieu n'y
/// change rien, ni la marque d'Ardoise dans l'un de ses fichiers (une
/// image de volume rangée là) : elle reste « étrangère », pas « volume
/// Ardoise abîmé ».
#[test]
fn a_foreign_partition_is_told_in_a_few_reads_whatever_it_holds() {
    // Sous Miri, où chaque octet coûte : une petite partition, et une
    // signature sur quatre.
    let (blocks, step) = if cfg!(miri) { (64, 4) } else { (10_000, 1) };
    for (name, at, mark) in foreign().into_iter().step_by(step) {
        let mut bytes = vec![0u8; blocks * BLOCK];
        bytes[at..at + mark.len()].copy_from_slice(mark);
        let mut dev = counting(bytes.clone());
        assert_eq!(examine(&dev), Ok(Content::Foreign(name)), "{name}");
        assert!(
            dev.reads.get() <= 16,
            "{name} : {} lectures",
            dev.reads.get()
        );
        dev.unreadable = Some(blocks as u64 / 2);
        assert_eq!(examine(&dev), Ok(Content::Foreign(name)), "{name}");
        let middle = (blocks / 2 + 1) * BLOCK;
        bytes[middle..middle + 8].copy_from_slice(b"ARDOISE\0");
        assert_eq!(
            examine(&counting(bytes)),
            Ok(Content::Foreign(name)),
            "{name}"
        );
    }
    // Une partition vierge, elle, est lue en entier avant d'être
    // formatée : une fois, puisqu'elle est ensuite un volume qui se monte.
    let dev = counting(vec![0u8; blocks * BLOCK]);
    assert_eq!(examine(&dev), Ok(Content::Blank));
    assert!(dev.reads.get() >= blocks as u64);
    let root = welcome();
    let fresh = Fresh {
        root: &root,
        uuid: UUID,
        time: 7,
    };
    let (w, _) = claim(dev, &fresh, WriteOptions::default()).unwrap();
    let dev = counting(w.into_device().bytes);
    assert_eq!(examine(&dev), Ok(Content::Ardoise));
    assert!(dev.reads.get() <= 16, "{} lectures", dev.reads.get());
}

/// Aléa fixé (SplitMix64) pour les essais d'activation.
struct Fixed(u64);

impl EntropySource for Fixed {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        for chunk in out.chunks_mut(8) {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
        Ok(())
    }
}

/// Les écritures d'un périphérique, dans l'ordre : bloc, contenu.
type Written = Vec<(u64, [u8; BLOCK])>;

/// Périphérique qui garde, dans l'ordre, chaque bloc qu'on lui écrit.
struct Tape {
    inner: Counting,
    log: Rc<RefCell<Written>>,
}

impl BlockDevice for Tape {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut [u8; BLOCK]) -> Result<(), IoError> {
        self.inner.read_block(index, buf)
    }
}

impl BlockDeviceMut for Tape {
    fn write_block(&mut self, index: u64, data: &[u8; BLOCK]) -> Result<(), IoError> {
        self.log.borrow_mut().push((index, *data));
        self.inner.write_block(index, data)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

/// Active le chiffrement sur `before` (un volume en clair), puis rejoue
/// l'activation coupée après chacune de ses écritures, et au milieu de
/// chacune (à chaque limite de secteur). Quelle que soit la coupure, le
/// démarrage suivant prend la partition : l'ancien volume tant que rien
/// n'est écrit, le volume neuf une fois construit, et entre les deux une
/// partition à reformater — jamais « abîmée », qui serait refusée pour
/// toujours (relecture de la 0.22.0, M4). Une fois reformatée, elle se
/// monte au démarrage d'après, sans être reformatée encore.
fn cut_everywhere(before: &[u8]) {
    let log = Rc::new(RefCell::new(Vec::new()));
    let tape = Tape {
        inner: counting(before.to_vec()),
        log: Rc::clone(&log),
    };
    let mut w = FsWriter::mount(tape, WriteOptions::default()).unwrap();
    let old = w.committed().superblock().uuid;
    w.set_entropy(Box::new(Fixed(5))).unwrap();
    w.reformat_encrypted(b"phrase d'essai, publique", 9)
        .unwrap();
    let after = w.into_device().inner.bytes;
    let log = log.borrow();
    assert!(log.len() > before.len() / BLOCK, "{} écritures", log.len());
    let root = welcome();
    let fresh = Fresh {
        root: &root,
        uuid: [0x31; 16],
        time: 11,
    };
    let mut image = before.to_vec();
    let mut reformatted = 0;
    for (k, (index, data)) in log.iter().enumerate() {
        // Coupée au milieu de l'écriture `k` (1 à 7 secteurs écrits), puis
        // juste après (8).
        for sectors in 1..=8 {
            let at = *index as usize * BLOCK;
            image[at..at + sectors * 512].copy_from_slice(&data[..sectors * 512]);
            let what = format!("écriture {k} (bloc {index}), {sectors} secteurs");
            let dev = counting(image.clone());
            let seen = examine(&dev).unwrap_or_else(|e| panic!("{what} : {e:?}"));
            match seen {
                Content::Unfinished => reformatted += 1,
                // Dès la première écriture, ce n'est plus l'ancien volume.
                Content::Ardoise => {
                    let uuid = FsWriter::mount(counting(image.clone()), WriteOptions::default())
                        .unwrap()
                        .committed()
                        .superblock()
                        .uuid;
                    assert_ne!(uuid, old, "{what} : l'ancien volume se monte encore");
                }
                other => panic!("{what} : {other:?}"),
            }
            let (w, origin) = claim(dev, &fresh, WriteOptions::default())
                .unwrap_or_else(|e| panic!("{what} : {e:?}"));
            assert_eq!(
                origin == Origin::Formatted,
                seen == Content::Unfinished,
                "{what}"
            );
            // Reformatée, c'est le volume neuf qui se monte, pas un reste
            // de l'ancien à l'une des places que la construction n'écrit
            // pas.
            if origin == Origin::Formatted {
                assert_eq!(w.committed().superblock().uuid, fresh.uuid, "{what}");
                assert_eq!(read(&w, b"accueil.txt"), b"bonjour", "{what}");
            }
            let next = counting(w.into_device().bytes);
            assert_eq!(
                examine(&next),
                Ok(Content::Ardoise),
                "{what} : second démarrage"
            );
        }
    }
    assert_eq!(image, after);
    assert!(reformatted > before.len() / BLOCK, "{reformatted}");
}

/// M4 : le volume tient toute sa partition.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_activation_cut_anywhere_leaves_a_partition_the_next_boot_takes() {
    cut_everywhere(&formatted());
}

/// Un volume qui a vécu : ses deux dernières générations sont aux quatre
/// places. Le reformatage n'en écrit que deux (la génération de
/// construction) : coupée juste après la marque, l'activation laissait
/// aux deux autres un superbloc plus récent que celui du volume refait,
/// que le montage prenait — sur un arbre réécrit.
fn lived() -> Vec<u8> {
    let mut w = FsWriter::mount(counting(formatted()), WriteOptions::default()).unwrap();
    let b = &mut budget();
    // Assez de validations pour que les arbres des dernières générations
    // soient loin du début, là où le reformatage n'écrit pas.
    for round in 0..9u8 {
        let name = [b'f', b'0' + round];
        let id = w
            .create(ardoise_format::OBJ_ROOT, &name, ObjectKind::File, b)
            .unwrap();
        w.write_at(id, 0, &[0x5A; 3 * BLOCK], b).unwrap();
        w.sync().unwrap();
    }
    assert!(w.committed().superblock().generation >= 10);
    w.into_device().bytes
}

/// M4 : le volume a plusieurs générations derrière lui.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_activation_cut_anywhere_on_a_volume_that_has_lived_is_taken_too() {
    cut_everywhere(&lived());
}

/// M4 : le volume est plus petit que sa partition, agrandie après coup.
/// Ses miroirs ne sont pas aux places de la partition : l'effacement des
/// superblocs les laissait, et une coupure juste après donnait une
/// partition « abîmée ».
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_activation_cut_anywhere_on_a_grown_partition_is_taken_too() {
    let mut bytes = lived();
    bytes.extend(residue().iter().take(40 * BLOCK));
    cut_everywhere(&bytes);
}

/// M4 : un fichier en clair du volume porte une image d'Ardoise, alignée
/// sur ses blocs. Tant que l'effacement ne l'a pas atteinte, sa marque
/// est sur la partition : elle ne la fait pas dire abîmée.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_activation_cut_anywhere_over_a_file_holding_a_volume_image_is_taken_too() {
    let mut w = FsWriter::mount(counting(formatted()), WriteOptions::default()).unwrap();
    let image = formatted();
    let b = &mut budget();
    let id = w
        .create(ardoise_format::OBJ_ROOT, b"image", ObjectKind::File, b)
        .unwrap();
    w.write_at(id, 0, &image[..8 * BLOCK], b).unwrap();
    w.sync().unwrap();
    let bytes = w.into_device().bytes;
    // La marque d'un superbloc est bien sur la partition, hors des places.
    let marks = (2..BLOCKS - 2)
        .filter(|&at| bytes[at * BLOCK..].starts_with(b"ARDOISE\0"))
        .count();
    assert!(marks >= 1, "l'image rangée n'est pas alignée sur un bloc");
    cut_everywhere(&bytes);
}
