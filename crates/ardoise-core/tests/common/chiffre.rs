//! Outils des essais du chiffrement au repos : aléa fixé (SplitMix64),
//! volumes activés. Jamais une vraie clé ni une vraie phrase.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation
)]

use std::cell::Cell;
use std::rc::Rc;

use ardoise_core::{
    Budget, BuildOptions, Dir, EntropySource, Error, Filesystem, FsWriter, MemDevice, RandomError,
    WriteOptions, build,
};
use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};

pub const PHRASE: &[u8] = b"phrase d'essai, publique";
pub const OTHER: &[u8] = b"une autre phrase d'essai";

/// Aléa des essais : SplitMix64 à graine fixée ; `alive` à faux, refuse.
pub struct Fixed {
    pub state: u64,
    pub alive: Rc<Cell<bool>>,
}

impl EntropySource for Fixed {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        if !self.alive.get() {
            return Err(RandomError);
        }
        for chunk in out.chunks_mut(8) {
            self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
        Ok(())
    }
}

pub fn source(seed: u64) -> (Box<dyn EntropySource>, Rc<Cell<bool>>) {
    let alive = Rc::new(Cell::new(true));
    let s = Fixed {
        state: seed,
        alive: alive.clone(),
    };
    (Box::new(s), alive)
}

/// Aléa qui répond `left` fois puis refuse : une panne qui survient au
/// milieu d'une opération (0.21.1, relecture A2).
pub struct Countdown {
    pub inner: Fixed,
    pub left: Rc<Cell<u64>>,
}

impl EntropySource for Countdown {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        let left = self.left.get();
        if left == 0 {
            return Err(RandomError);
        }
        self.left.set(left - 1);
        self.inner.fill(out)
    }
}

pub fn countdown(seed: u64) -> (Box<dyn EntropySource>, Rc<Cell<u64>>) {
    let left = Rc::new(Cell::new(u64::MAX));
    let s = Countdown {
        inner: Fixed {
            state: seed,
            alive: Rc::new(Cell::new(true)),
        },
        left: left.clone(),
    };
    (Box::new(s), left)
}

pub fn budget() -> Budget {
    Budget::new(1 << 20)
}

pub fn blank(blocks: u64) -> MemDevice {
    let mut dev = MemDevice::new(blocks);
    let opts = BuildOptions {
        total_blocks: blocks,
        uuid: [7; 16],
        time: 1_000,
        reserved_blocks: None,
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    dev
}

pub fn mount(dev: MemDevice, seed: u64) -> FsWriter<MemDevice> {
    mount_with(dev, seed, WriteOptions::default())
}

pub fn mount_with(dev: MemDevice, seed: u64, opts: WriteOptions) -> FsWriter<MemDevice> {
    let mut w = FsWriter::mount(dev, opts).unwrap();
    w.set_entropy(source(seed).0).unwrap();
    w
}

/// Un volume activé, `prive` (domaine chiffré) et `home` (en clair) ; rend
/// aussi la clé de secours.
pub struct Vol {
    pub w: FsWriter<MemDevice>,
    pub recovery: [u8; 32],
    pub prive: u64,
    pub home: u64,
}

pub fn activated() -> Vol {
    let mut w = mount(blank(2048), 1);
    let recovery = w.activate(PHRASE).unwrap();
    let b = &mut budget();
    let prive = w
        .create(OBJ_ROOT, b"prive", ObjectKind::Directory, b)
        .unwrap();
    let home = w
        .create(OBJ_ROOT, b"home", ObjectKind::Directory, b)
        .unwrap();
    let d = w
        .create_encrypted_domain(u64::MAX, 0, 0, DomainKind::Config)
        .unwrap();
    w.set_domain(prive, d, b).unwrap();
    let h = w.create_domain(u64::MAX, 0, 0, DomainKind::User).unwrap();
    w.set_domain(home, h, b).unwrap();
    w.sync().unwrap();
    Vol {
        w,
        recovery,
        prive,
        home,
    }
}

pub fn put(w: &mut FsWriter<MemDevice>, dir: u64, name: &[u8], data: &[u8]) -> u64 {
    let b = &mut budget();
    let id = w.create(dir, name, ObjectKind::File, b).unwrap();
    w.write_at(id, 0, data, b).unwrap();
    id
}

pub fn read(fs: &Filesystem<MemDevice>, id: u64) -> Result<Vec<u8>, Error> {
    let size = fs.stat(id, &mut budget())?.size;
    let mut out = vec![0u8; size as usize];
    let n = fs.read_at(id, 0, &mut out, &mut budget())?;
    out.truncate(n);
    Ok(out)
}

pub fn image(dev: &MemDevice) -> Vec<u8> {
    dev.to_bytes()
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Octets « aléatoires » publics, propres à un essai.
pub fn witness(seed: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    Fixed {
        state: seed,
        alive: Rc::new(Cell::new(true)),
    }
    .fill(&mut out)
    .unwrap();
    out
}

pub fn reopen(w: FsWriter<MemDevice>) -> Filesystem<MemDevice> {
    Filesystem::mount(w.into_device()).unwrap()
}
