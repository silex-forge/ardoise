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
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::vec::Vec;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildOptions, CheckLimits, Dir, Error, Filesystem,
    FsWriter, IoError, MemDevice, Op, WriteOptions, build, check,
};
use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, Domain, DomainKind, OBJ_ROOT, ObjectKind, Pointer,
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

/// Refus faute de place, de quota ou de mémoire. Le modèle ne compte pas
/// les blocs ; il **juge** ces refus par des bornes ([`Need`]) : un refus
/// n'est légitime que si la ressource pouvait manquer.
pub fn space(e: Error) -> bool {
    matches!(
        e,
        Error::QuotaExceeded | Error::NoSpace | Error::PendingLimit
    )
}

/// Ce qu'une opération peut coûter **au plus**, compté large par le banc
/// sans rien demander au cœur : blocs écrits ou comptés, octets tenus en
/// mémoire, domaines dont l'usage peut monter, dossiers qui reçoivent une
/// entrée.
#[derive(Clone, Debug, Default)]
pub struct Need {
    pub blocks: u64,
    pub bytes: u64,
    pub domains: Vec<u32>,
    pub dirs: Vec<u64>,
}

const BLOCK: u64 = BLOCK_SIZE as u64;
/// Un granule d'écriture : 16 blocs.
const GRANULE: u64 = 16 * BLOCK;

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
    /// Mémoire des modifications en attente, au plus.
    pub max_pending: u64,
    /// Borne haute des blocs que la validation en attente écrira.
    pub pending_blocks: u64,
    /// Opérations acceptées depuis la dernière validation.
    pub pending_ops: u64,
    /// Blocs écrits depuis la dernière validation, par fichier vivant : le
    /// cœur les tient forcément en mémoire.
    pub fresh: BTreeMap<u64, BTreeSet<u64>>,
    /// Validations réussies (choix du fichier de la sonde).
    pub syncs: u64,
    /// Opérations refusées faute de mémoire en attente.
    pub limited: u64,
}

pub const NAMES: [&str; 6] = ["a", "b", "c", "d", "été", "un nom nettement plus long.txt"];
const OFFSETS: [u64; 8] = [0, 1, 3000, 4096, 5000, 65_530, 70_000, 200_000];
const LENGTHS: [usize; 7] = [1, 10, 100, 3072, 3073, 5000, 70_000];

impl<D: BlockDeviceMut> World<D> {
    pub fn new(dev: D) -> Self {
        Self::with_options(dev, WriteOptions::default())
    }

    pub fn with_options(dev: D, opts: WriteOptions) -> Self {
        let w = FsWriter::mount(dev, opts).unwrap();
        let m = Model::new(w.committed().superblock().next_object);
        let mut world = Self {
            w,
            committed: m.clone(),
            m,
            clock: 1_766_000_000_000_000_000,
            refused: 0,
            floored: false,
            max_pending: opts.max_pending,
            pending_blocks: 0,
            pending_ops: 0,
            fresh: BTreeMap::new(),
            syncs: 0,
            limited: 0,
        };
        world.floored = world.above_floor();
        world
    }

    /// Crée à la racine un dossier « quota » dans un domaine neuf limité à
    /// `limit` blocs et à 12 objets (0.18.0) : les opérations tirées y
    /// rencontrent les deux quotas et les déplacements entre domaines.
    pub fn quota(&mut self, limit: u64) -> u64 {
        let domain = self.w.create_domain(limit, 1, 1, DomainKind::Data).unwrap();
        self.w.set_object_limit(domain, 12).unwrap();
        let dir = self.create(OBJ_ROOT, b"quota", true).unwrap();
        self.set_domain(dir, domain).unwrap();
        dir
    }

    /// Range un objet vide dans un domaine, au cœur et au modèle.
    pub fn set_domain(&mut self, id: u64, domain: u32) -> Result<(), Error> {
        let real = self.w.set_domain(id, domain, &mut budget());
        if real.is_ok() {
            self.m.set_domain(id, domain);
        }
        real
    }

    /// Range un objet, vide ou non, dans un domaine, au cœur et au modèle
    /// (`FsWriter::move_to_domain`).
    pub fn move_to_domain(&mut self, id: u64, domain: u32) -> Result<(), Error> {
        let real = self.w.move_to_domain(id, domain, &mut budget());
        if real.is_ok() {
            self.m.set_domain(id, domain);
        }
        real
    }

    fn free(&self) -> u64 {
        let sb = self.w.committed().superblock();
        sb.total_blocks - sb.used_blocks
    }

    /// Borne haute, indépendante du cœur, de ce qu'il peut garder libre :
    /// la carte d'espace deux fois, un huitième de la réserve pour un
    /// dossier, trois chemins de table, la table des domaines, et de la
    /// marge.
    fn floor_bound(&self) -> u64 {
        let sb = self.w.committed().superblock();
        let map = sb.total_blocks / BITMAP_BITS + 4;
        2 * map + sb.reserved_blocks / 8 + 3 * 7 + self.w.domains().len() as u64 / 32 + 16
    }

    /// Nœuds d'arbre d'un fichier de `len` octets, au plus.
    fn tree_bound(len: u64) -> u64 {
        len / BLOCK / 96 + 3
    }

    /// Ce que coûte au plus la réécriture du dossier `dir` pour une entrée.
    fn dir_need(&self, dir: u64) -> Need {
        let entries = match self.m.nodes.get(&dir) {
            Some(Node::Dir(d)) => d.len() as u64,
            _ => 0,
        };
        Need {
            blocks: 8 + entries / 4,
            bytes: 4 * BLOCK,
            domains: [self.m.domain(dir)].into(),
            dirs: [dir].into(),
        }
    }

    fn file_len(&self, id: u64) -> u64 {
        match self.m.nodes.get(&id) {
            Some(Node::File(data)) => data.len() as u64,
            _ => 0,
        }
    }

    /// Ce que coûte au plus d'écrire `len` octets à `offset` dans `id`, ou
    /// de le couper à `offset` (`len` nul).
    fn file_need(&self, id: u64, offset: u64, len: u64) -> Need {
        let end = (offset + len).max(self.file_len(id));
        let granules = len / GRANULE + 2;
        Need {
            blocks: 16 * granules + Self::tree_bound(end) + 2,
            bytes: GRANULE * granules + 1024,
            domains: [self.m.domain(id)].into(),
            dirs: Vec::new(),
        }
    }

    fn add(mut a: Need, b: Need) -> Need {
        a.blocks += b.blocks;
        a.bytes += b.bytes;
        a.domains.extend(b.domains);
        a.dirs.extend(b.dirs);
        a
    }

    fn rename_need(&self, from: (u64, &[u8]), to: u64) -> Need {
        let mut need = Self::add(self.dir_need(from.0), self.dir_need(to));
        // Un fichier déplacé est recompté dans le domaine d'arrivée.
        if let Ok(id) = self.m.lookup(from.0, from.1) {
            let len = self.file_len(id);
            need.blocks += len / BLOCK + Self::tree_bound(len) + 2;
        }
        need
    }

    /// Juge un refus du cœur là où le modèle acceptait : il n'est légitime
    /// que si la ressource pouvait manquer, comptée au plus large. `mem` et
    /// `usage` sont la mémoire en attente et les domaines d'avant
    /// l'opération.
    fn judge(&self, refusal: Error, need: &Need, mem: u64, usage: &[Domain]) {
        let sb = self.w.committed().superblock();
        let what = format!("{refusal:?} à tort : {need:?}");
        match refusal {
            Error::NoSpace => {
                let user = need.domains.iter().any(|d| *d != 0);
                let kept = self.floor_bound() + if user { sb.reserved_blocks } else { 0 };
                let room = self.free() < self.pending_blocks + need.blocks + kept;
                // Ou un dossier au bout de ce que le plancher couvre.
                let allowance = (sb.reserved_blocks / 8).max(1);
                let capped = need.dirs.iter().any(|d| match self.m.nodes.get(d) {
                    Some(Node::Dir(entries)) => entries.len() as u64 >= 12 * allowance,
                    _ => false,
                });
                assert!(room || capped, "{what} ; {} blocs libres", self.free());
            }
            Error::QuotaExceeded => {
                // Faute de blocs, ou d'objets (0.18.0) : un domaine plein
                // refuse l'objet de plus qu'une création ou un déplacement
                // y range.
                let short = need.domains.iter().any(|d| {
                    usage.get(*d as usize).is_some_and(|dom| {
                        *d != 0
                            && (dom.usage.saturating_add(need.blocks) > dom.limit
                                || dom.objects >= dom.objects_limit)
                    })
                });
                assert!(short, "{what} ; usages {usage:?}");
            }
            Error::PendingLimit => {
                assert!(mem + need.bytes > self.max_pending, "{what} ; {mem} octets");
            }
            _ => {}
        }
    }

    /// Applique une opération au cœur et au modèle et compare les deux
    /// verdicts. Un refus faute de place, de quota ou de mémoire, que le
    /// modèle ne prononce pas, est jugé ([`Self::judge`]) puis annulé dans
    /// le modèle ; une opération acceptée ne dépasse aucune borne.
    fn run<T: PartialEq + core::fmt::Debug>(
        &mut self,
        need: &Need,
        real: impl FnOnce(&mut FsWriter<D>) -> Result<T, Error>,
        model: impl FnOnce(&mut Model) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.tick();
        // Validé ou abandonné sans passer par le banc : aucun objet
        // n'attend plus (un domaine créé peut attendre, il ne tient rien).
        if self.w.pending_memory() == 0 {
            self.settled();
        }
        let before = self.m.clone();
        let mem = self.w.pending_memory();
        let usage: Vec<Domain> = self.w.domains().to_vec();
        let real = real(&mut self.w);
        let model = model(&mut self.m);
        match (&real, &model) {
            (Err(e), verdict) if space(*e) => {
                if verdict.is_ok() {
                    self.judge(*e, need, mem, &usage);
                }
                // Sans effet : ni au modèle, ni au cœur.
                self.m = before;
                self.refused += 1;
                self.limited += u64::from(*e == Error::PendingLimit);
                assert_eq!(self.w.pending_memory(), mem);
            }
            _ => assert_eq!(real, model),
        }
        if real.is_ok() {
            self.pending_blocks += need.blocks;
            self.pending_ops += 1;
        }
        real
    }

    /// Plus rien n'attend : les comptes du banc repartent de zéro.
    fn settled(&mut self) {
        self.pending_blocks = 0;
        self.pending_ops = 0;
        self.fresh.clear();
    }

    /// Bornes de la mémoire en attente : jamais au-delà du plafond, jamais
    /// en deçà de ce que les fichiers vivants ont reçu depuis la dernière
    /// validation.
    fn held(&mut self) {
        let m = &self.m;
        self.fresh
            .retain(|id, _| matches!(m.nodes.get(id), Some(Node::File(_))));
        for (id, blocks) in &mut self.fresh {
            let len = match m.nodes.get(id) {
                Some(Node::File(data)) => data.len() as u64,
                _ => 0,
            };
            blocks.retain(|b| *b < len.div_ceil(BLOCK));
        }
        let least: u64 = self.fresh.values().map(|b| b.len() as u64 * BLOCK).sum();
        let mem = self.w.pending_memory();
        assert!(mem <= self.max_pending, "{mem} octets en attente");
        assert!(mem >= least, "{mem} octets comptés, {least} tenus au moins");
    }

    fn tick(&mut self) {
        self.clock += 1_000;
        self.w.set_clock(self.clock);
    }

    pub fn create(&mut self, parent: u64, name: &[u8], dir: bool) -> Result<u64, Error> {
        let kind = if dir {
            ObjectKind::Directory
        } else {
            ObjectKind::File
        };
        let need = self.dir_need(parent);
        let r = self.run(
            &need,
            |w| w.create(parent, name, kind, &mut budget()),
            |m| m.create(parent, name, dir),
        );
        self.held();
        r
    }

    pub fn write(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let need = self.file_need(id, offset, data.len() as u64);
        let r = self.run(
            &need,
            |w| w.write_at(id, offset, data, &mut budget()),
            |m| m.write_at(id, offset, data),
        );
        if r.is_ok() && !data.is_empty() {
            let end = (offset + data.len() as u64).div_ceil(BLOCK);
            self.fresh
                .entry(id)
                .or_default()
                .extend(offset / BLOCK..end);
        }
        self.held();
        r
    }

    pub fn truncate(&mut self, id: u64, size: u64) -> Result<(), Error> {
        let need = self.file_need(id, size, 0);
        let r = self.run(
            &need,
            |w| w.truncate(id, size, &mut budget()),
            |m| m.truncate(id, size),
        );
        // Vider un fichier ne demande rien : jamais refusé faute de place.
        assert!(size != 0 || !matches!(r, Err(Error::NoSpace)), "{r:?}");
        self.held();
        r
    }

    pub fn remove(&mut self, dir: u64, name: &[u8]) -> Result<(), Error> {
        let need = self.dir_need(dir);
        let r = self.run(
            &need,
            |w| w.remove(dir, name, &mut budget()),
            |m| m.remove(dir, name),
        );
        self.held();
        r
    }

    pub fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
    ) -> Result<(), Error> {
        let need = self.rename_need(from, to.0);
        let r = self.run(
            &need,
            |w| w.rename(from, to, replace, &mut budget()),
            |m| m.rename(from, to, replace),
        );
        self.held();
        r
    }

    pub fn apply(&mut self, ops: &[Op<'_>]) -> Result<(), Error> {
        let need = ops.iter().fold(Need::default(), |need, op| {
            let one = match *op {
                Op::Rename {
                    from_dir,
                    from_name,
                    to_dir,
                    ..
                } => self.rename_need((from_dir, from_name), to_dir),
                Op::Remove { dir, .. } | Op::CreateDir { dir, .. } => self.dir_need(dir),
                Op::Truncate { id, size } => self.file_need(id, size, 0),
            };
            Self::add(need, one)
        });
        let r = self.run(&need, |w| w.apply(ops, &mut budget()), |m| m.apply(ops));
        self.held();
        r
    }

    /// La génération validée laisse-t-elle libre le plancher des
    /// libérations ? À demander sans modification en attente.
    pub fn above_floor(&self) -> bool {
        let sb = self.w.committed().superblock();
        sb.used_blocks + self.w.floor_blocks() <= sb.total_blocks
    }

    /// L'état en attente du cœur égale le modèle ; aucun domaine ne dépasse
    /// ses limites ; chacun compte les objets que le modèle y range (le
    /// système, aucun).
    pub fn same(&self) {
        assert_eq!(paths_of(&self.w).unwrap(), self.m.paths());
        for (i, d) in self.w.domains().iter().enumerate() {
            assert!(d.usage <= d.limit, "{d:?}");
            assert!(d.objects <= d.objects_limit, "{d:?}");
            let modelled = self
                .m
                .nodes
                .keys()
                .filter(|&&id| i != 0 && self.m.domain(id) as usize == i)
                .count() as u64;
            assert_eq!(d.objects, modelled, "domaine {i} : {d:?}");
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
    /// Valide ; le volume écrit est sain et égale le modèle. Une
    /// validation refusée faute de place est jugée comme un refus
    /// d'opération, puis abandonnée.
    pub fn sync(&mut self) {
        self.tick();
        let synced = self.w.sync();
        match synced {
            Err(Error::NoSpace) => {
                // Les chemins de la table des objets, par objet touché.
                let need = self.pending_blocks + 8 * self.pending_ops + self.floor_bound();
                assert!(
                    self.free() < need,
                    "validation refusée à tort : {} blocs libres, {need} au plus demandés",
                    self.free()
                );
            }
            Err(Error::QuotaExceeded) => {
                // La fragmentation a coûté un nœud d'arbre à un domaine.
                let short = self
                    .w
                    .domains()
                    .iter()
                    .skip(1)
                    .any(|d| d.limit.saturating_sub(d.usage) < self.pending_blocks);
                assert!(short, "quota refusé à tort à la validation");
            }
            _ => {}
        }
        match synced {
            Err(Error::NoSpace | Error::QuotaExceeded) => {
                self.w.discard().unwrap();
                self.m = self.committed.clone();
                self.refused += 1;
            }
            r => {
                let _report = r.unwrap();
                self.syncs += 1;
            }
        }
        self.settled();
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
        if above {
            self.probe();
        }
    }

    /// La promesse du plancher, mise à l'épreuve sur une copie du volume
    /// validé : la suppression d'un fichier, puis la troncature à zéro d'un
    /// autre, chacune validée seule, passent — quel que soit le
    /// remplissage. Le volume du banc n'est pas touché.
    fn probe(&self) {
        let files: Vec<u64> = self
            .m
            .nodes
            .iter()
            .filter(|(_, n)| matches!(n, Node::File(_)))
            .map(|(id, _)| *id)
            .collect();
        if files.is_empty() {
            return;
        }
        let pick = |k: u64| files[((self.syncs + k) % files.len() as u64) as usize];
        let (gone, cut) = (pick(0), pick(1));
        let dir = self.m.parents[&gone];
        let Some(Node::Dir(entries)) = self.m.nodes.get(&dir) else {
            panic!("dossier {dir} absent du modèle");
        };
        let name = entries.iter().find(|(_, id)| **id == gone).unwrap().0;
        let copy = self.w.committed().device().snapshot();
        let mut w = FsWriter::mount(copy, WriteOptions::default()).unwrap();
        w.remove(dir, name, &mut budget()).unwrap();
        w.sync().unwrap();
        if cut != gone {
            w.truncate(cut, 0, &mut budget()).unwrap();
            w.sync().unwrap();
        }
    }
}
