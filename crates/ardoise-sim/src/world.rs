//! Banc d'essai de l'écriture : un volume neuf, un tirage, et un « monde »
//! qui applique chaque opération au cœur et au modèle de référence et
//! compare leurs verdicts. Partagé par les tests, la campagne de coupures
//! et le fuzzing ; il **panique** dès qu'ils divergent : c'est son rôle.
#![allow(
    missing_docs,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::missing_panics_doc,
    clippy::missing_errors_doc
)]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildOptions, CheckLimits, Dir, Error, Filesystem,
    FsWriter, IoError, MemDevice, Op, WriteOptions, build, check,
};
use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, DomainKind, OBJ_ROOT, ObjectKind, Pointer,
    RADIX_FANOUT, Superblock, bitmap_set, crc32c::crc32c, encode_radix, radix_entry, seal_bitmap,
};

use crate::SimDisk;
use crate::model::{Model, Node, Paths, paths_of};

/// Périphérique dont on peut prendre l'image telle qu'écrite.
pub trait Snapshot {
    fn snapshot(&self) -> MemDevice;
}

impl Snapshot for MemDevice {
    fn snapshot(&self) -> MemDevice {
        self.clone()
    }
}

impl Snapshot for SimDisk {
    fn snapshot(&self) -> MemDevice {
        self.current()
    }
}

pub fn budget() -> Budget {
    Budget::new(1 << 24)
}

/// Volume vide de `blocks` blocs.
pub fn empty(blocks: u64) -> MemDevice {
    let mut dev = MemDevice::new(blocks);
    let opts = BuildOptions {
        total_blocks: blocks,
        uuid: [0x5A; 16],
        time: 1_765_000_000_000_000_000,
        reserved_blocks: None,
    };
    build(&mut dev, &Dir::new(), &opts).unwrap();
    dev
}

/// Volume vide de trois feuilles de carte d'espace, blocs de la carte
/// croisés : la racine et la feuille 2 sont rangées dans la feuille 1, qui
/// ne porte rien d'autre, et la feuille 1 dans la feuille 2. Sain, et
/// atteignable par un écrivain dont le curseur a fait le tour du volume ;
/// fabriqué ici à la main pour ne pas écrire 250 Mio. La validation
/// suivante vide la feuille 1 en cours de route : la racine libérée au
/// premier tour la fait réécrire, l'ancien bloc de la feuille 2 libéré au
/// troisième la laisse sans un bit, et le bloc qu'elle venait de recevoir
/// est rendu aussitôt.
pub fn tangled() -> MemDevice {
    let mut dev = empty(2 * BITMAP_BITS + 600);
    let sb = *Filesystem::mount(&dev).unwrap().superblock();
    assert_eq!(sb.space_map.level, 0);
    let read = |dev: &MemDevice, at: u64| {
        let mut b = [0u8; BLOCK_SIZE];
        dev.read_block(at, &mut b).unwrap();
        b
    };
    let root = read(&dev, sb.space_map.block);
    let mut entries: Vec<Option<Pointer>> = (0..RADIX_FANOUT)
        .map(|i| radix_entry(&root, i).unwrap())
        .collect();
    let (p0, p2) = (entries[0].unwrap(), entries[2].unwrap());
    assert!(entries[1].is_none() && p2.block < BITMAP_BITS);
    let (mut bits0, mut bits2) = (read(&dev, p0.block), read(&dev, p2.block));
    // Nouvelles places : racine et feuille 2 dans la feuille 1, feuille 1
    // dans la feuille 2.
    let (new_root, new_leaf2, new_leaf1) =
        (BITMAP_BITS + 100, BITMAP_BITS + 101, 2 * BITMAP_BITS + 50);
    let mut seal = |index: u64, at: u64, birth: u64, bits: &mut [u8; BLOCK_SIZE]| {
        seal_bitmap(bits, index, birth).unwrap();
        dev.write_block(at, bits).unwrap();
        Some(Pointer {
            block: at,
            birth,
            checksum: crc32c(bits),
            kind: BlockKind::Bitmap,
            level: 0,
        })
    };
    bitmap_set(&mut bits0, sb.space_map.block, false);
    bitmap_set(&mut bits0, p2.block, false);
    entries[0] = seal(0, p0.block, p0.birth, &mut bits0);
    let mut bits1 = [0u8; BLOCK_SIZE];
    bitmap_set(&mut bits1, 100, true);
    bitmap_set(&mut bits1, 101, true);
    entries[1] = seal(1, new_leaf1, sb.generation, &mut bits1);
    bitmap_set(&mut bits2, 50, true);
    entries[2] = seal(2, new_leaf2, p2.birth, &mut bits2);
    let root = encode_radix(&entries, BlockKind::SpaceMap, 0, 0, sb.space_map.birth).unwrap();
    dev.write_block(new_root, &root).unwrap();
    let mut forged = sb;
    forged.space_map.block = new_root;
    forged.space_map.checksum = crc32c(&root);
    // Un bloc de plus : la feuille 1 de la carte.
    forged.used_blocks += 1;
    for mirror in [false, true] {
        let copy = Superblock { mirror, ..forged };
        dev.write_block(copy.location(), &copy.encode().unwrap())
            .unwrap();
    }
    dev
}

/// Écritures posées par-dessus une image qu'on ne modifie pas : remonter
/// en écriture un état après coupure sans copier un grand volume.
pub struct Overlay<'a> {
    base: &'a MemDevice,
    over: BTreeMap<u64, Box<Block>>,
}

impl<'a> Overlay<'a> {
    pub fn new(base: &'a MemDevice) -> Self {
        Self {
            base,
            over: BTreeMap::new(),
        }
    }
}

impl BlockDevice for Overlay<'_> {
    fn block_count(&self) -> u64 {
        self.base.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        match self.over.get(&index) {
            Some(b) => {
                *buf = **b;
                Ok(())
            }
            None => self.base.read_block(index, buf),
        }
    }
}

impl BlockDeviceMut for Overlay<'_> {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        if index >= self.base.block_count() {
            return Err(IoError);
        }
        self.over.insert(index, Box::new(*data));
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

/// Monte `image` en lecture, exige un volume sain, rend son contenu.
pub fn sound<D: BlockDevice>(image: &D) -> Paths {
    let fs = Filesystem::mount(image).unwrap();
    let r = check(&fs, &CheckLimits::default());
    assert!(r.errors.is_empty() && !r.truncated, "{:?}", r.errors);
    paths_of(&fs).unwrap()
}

/// xorshift64.
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }

    pub fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next_u64() >> 24) as u8).collect()
    }
}

/// Refus qui dépendent de la place ou des domaines, que le modèle ne
/// connaît pas.
pub fn space(e: Error) -> bool {
    matches!(
        e,
        Error::QuotaExceeded | Error::NoSpace | Error::PendingLimit | Error::CrossDomain
    )
}

/// Le cœur et le modèle, menés ensemble.
pub struct World<D: BlockDeviceMut> {
    pub w: FsWriter<D>,
    pub m: Model,
    pub clock: u64,
    /// Opérations refusées faute de place.
    pub refused: u64,
    /// Le modèle à la dernière validation réussie.
    pub committed: Model,
    /// La génération validée a-t-elle laissé libre le plancher des
    /// libérations ? Une fois vrai, toujours vrai (conception, 5.11).
    pub floored: bool,
}

pub const NAMES: [&str; 6] = ["a", "b", "c", "d", "été", "un nom nettement plus long.txt"];
const OFFSETS: [u64; 8] = [0, 1, 3000, 4096, 5000, 65_530, 70_000, 200_000];
const LENGTHS: [usize; 7] = [1, 10, 100, 3072, 3073, 5000, 70_000];

impl<D: BlockDeviceMut> World<D> {
    pub fn new(dev: D) -> Self {
        let w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
        let m = Model::new(w.committed().superblock().next_object);
        let mut world = Self {
            w,
            committed: m.clone(),
            m,
            clock: 1_766_000_000_000_000_000,
            refused: 0,
            floored: false,
        };
        world.floored = world.above_floor();
        world
    }

    /// Crée à la racine un dossier « quota » dans un domaine neuf limité à
    /// `limit` blocs : les opérations tirées y rencontrent le quota et les
    /// déplacements entre domaines.
    pub fn quota(&mut self, limit: u64) -> u64 {
        let domain = self.w.create_domain(limit, 1, 1, DomainKind::Data).unwrap();
        let dir = self.create(OBJ_ROOT, b"quota", true).unwrap();
        self.w.set_domain(dir, domain, &mut budget()).unwrap();
        dir
    }

    /// Compare les deux verdicts ; un refus faute de place annule
    /// l'opération dans le modèle.
    fn settle<T: PartialEq + core::fmt::Debug>(
        &mut self,
        before: Model,
        real: Result<T, Error>,
        model: Result<T, Error>,
    ) -> Result<T, Error> {
        match (&real, &model) {
            (Err(e), _) if space(*e) => {
                self.m = before;
                self.refused += 1;
            }
            _ => assert_eq!(real, model),
        }
        real
    }

    fn tick(&mut self) {
        self.clock += 1_000;
        self.w.set_clock(self.clock);
    }

    pub fn create(&mut self, parent: u64, name: &[u8], dir: bool) -> Result<u64, Error> {
        self.tick();
        let before = self.m.clone();
        let kind = if dir {
            ObjectKind::Directory
        } else {
            ObjectKind::File
        };
        let real = self.w.create(parent, name, kind, &mut budget());
        let model = self.m.create(parent, name, dir);
        self.settle(before, real, model)
    }

    pub fn write(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.tick();
        let before = self.m.clone();
        let real = self.w.write_at(id, offset, data, &mut budget());
        let model = self.m.write_at(id, offset, data);
        self.settle(before, real, model)
    }

    pub fn truncate(&mut self, id: u64, size: u64) -> Result<(), Error> {
        self.tick();
        let before = self.m.clone();
        let real = self.w.truncate(id, size, &mut budget());
        let model = self.m.truncate(id, size);
        self.settle(before, real, model)
    }

    pub fn remove(&mut self, dir: u64, name: &[u8]) -> Result<(), Error> {
        self.tick();
        let before = self.m.clone();
        let real = self.w.remove(dir, name, &mut budget());
        let model = self.m.remove(dir, name);
        self.settle(before, real, model)
    }

    pub fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
    ) -> Result<(), Error> {
        self.tick();
        let before = self.m.clone();
        let real = self.w.rename(from, to, replace, &mut budget());
        let model = self.m.rename(from, to, replace);
        self.settle(before, real, model)
    }

    pub fn apply(&mut self, ops: &[Op<'_>]) -> Result<(), Error> {
        self.tick();
        let before = self.m.clone();
        let real = self.w.apply(ops, &mut budget());
        let model = self.m.apply(ops);
        self.settle(before, real, model)
    }

    /// La génération validée laisse-t-elle libre le plancher des
    /// libérations ? À demander sans modification en attente.
    pub fn above_floor(&self) -> bool {
        let sb = self.w.committed().superblock();
        sb.used_blocks + self.w.floor_blocks() <= sb.total_blocks
    }

    /// L'état en attente du cœur égale le modèle ; aucun domaine ne dépasse
    /// sa limite.
    pub fn same(&self) {
        assert_eq!(paths_of(&self.w).unwrap(), self.m.paths());
        for d in self.w.domains() {
            assert!(d.usage <= d.limit, "{d:?}");
        }
    }

    fn ids(&self, dirs: bool) -> Vec<u64> {
        self.m
            .nodes
            .iter()
            .filter(|(_, n)| matches!(n, Node::Dir(_)) == dirs)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Une opération tirée au hasard (jamais de validation).
    pub fn random(&mut self, rng: &mut Rng) {
        let dirs = self.ids(true);
        let files = self.ids(false);
        let dir = rng.pick(&dirs);
        let name = rng.pick(&NAMES).as_bytes();
        // De temps en temps, un identifiant qui n'est pas du genre attendu.
        let file = if files.is_empty() || rng.below(20) == 0 {
            rng.pick(&dirs)
        } else {
            rng.pick(&files)
        };
        match rng.below(100) {
            0..20 => {
                let _ = self.create(dir, name, false);
            }
            20..30 => {
                let _ = self.create(dir, name, true);
            }
            30..60 => {
                let len = rng.pick(&LENGTHS);
                let data = rng.bytes(len);
                let _ = self.write(file, rng.pick(&OFFSETS), &data);
            }
            60..70 => {
                let size = rng.pick(&OFFSETS) + rng.below(3);
                let _ = self.truncate(file, size);
            }
            70..80 => {
                let _ = self.remove(dir, name);
            }
            80..93 => {
                let to = (rng.pick(&dirs), rng.pick(&NAMES).as_bytes());
                let _ = self.rename((dir, name), to, rng.below(2) == 0);
            }
            _ => {
                let other = rng.pick(&dirs);
                let second = rng.pick(&NAMES).as_bytes();
                let all = [
                    Op::Rename {
                        from_dir: dir,
                        from_name: name,
                        to_dir: other,
                        to_name: second,
                        replace: true,
                    },
                    Op::CreateDir { dir, name },
                    Op::Truncate {
                        id: file,
                        size: rng.pick(&OFFSETS),
                    },
                    Op::Remove {
                        dir: other,
                        name: second,
                    },
                    Op::CreateDir {
                        dir: OBJ_ROOT,
                        name: second,
                    },
                ];
                let n = 1 + rng.below(all.len() as u64) as usize;
                let _ = self.apply(&all[..n]);
            }
        }
    }
}

impl<D: BlockDeviceMut + Snapshot> World<D> {
    /// Valide ; le volume écrit est sain et égale le modèle.
    pub fn sync(&mut self) {
        self.tick();
        match self.w.sync() {
            // Volume plein : la validation n'a rien écrit ; on abandonne.
            Err(Error::NoSpace | Error::QuotaExceeded) => {
                self.w.discard().unwrap();
                self.m = self.committed.clone();
                self.refused += 1;
            }
            r => drop(r.unwrap()),
        }
        self.committed = self.m.clone();
        assert_eq!(
            sound(&self.w.committed().device().snapshot()),
            self.m.paths()
        );
        self.same();
        // Le plancher des libérations, une fois libre, le reste.
        let above = self.above_floor();
        assert!(above || !self.floored, "plancher entamé par une validation");
        self.floored = above;
    }
}
