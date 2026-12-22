//! Cibles de fuzzing. Chaque cas est entièrement déterminé par sa graine ;
//! une cible rend l'issue du cas (pour les comptes) ou panique si un
//! invariant est violé (le banc affiche alors la graine et la commande qui
//! rejoue le cas).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use ardoise_core::{
    BlockDevice, Budget, BuildOptions, CheckLimits, CopyState, Dir, Entry, Error, Filesystem,
    FsWriter, IoError, MemDevice, Op, ScrubCursor, Secret, WriteOptions, build, check,
    memory_bound,
};
use ardoise_format::{
    BLOCK_SIZE, Block, DirNode, ExtentNode, MAX_DOMAINS, OBJ_ROOT, ObjectKind, ObjectNode,
    Superblock, positions,
};

use crate::layout::{BlockCount, ItemKind, Layout};
use crate::mutate::{Field, mutate};
use crate::rng::{Rng, RngExt};
use crate::tree as forest;
use ardoise_sim::world::{self, World};

/// Noms des cibles.
pub const TARGETS: &[&str] = &[
    "image",
    "superblock",
    "node",
    "tree_node",
    "roundtrip",
    "write",
    "write_hostile",
    "gpt",
    "ext4",
    "derive",
    "sealed",
    "blocs",
];

/// Issue d'un cas : nom de l'issue et, pour `image`, le champ muté et s'il a
/// été détecté.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Issue (« accepted », variante d'erreur…).
    pub label: String,
    /// Champ muté (cible `image`).
    pub field: Option<&'static str>,
    /// La mutation a été détectée (cible `image`).
    pub detected: bool,
}

impl Outcome {
    pub(crate) fn plain(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            field: None,
            detected: false,
        }
    }
}

/// Exécute un cas de la cible `name`.
///
/// # Panics
/// Si un invariant est violé : c'est le but.
pub fn run(name: &str, seed: u64) -> Outcome {
    match name {
        "image" => image(seed),
        "superblock" => superblock(seed),
        "node" => node(seed),
        "tree_node" => tree_node(seed),
        "roundtrip" => roundtrip(seed),
        "write" => write(seed),
        "write_hostile" => write_hostile(seed),
        "gpt" => crate::foreign::gpt(seed),
        "ext4" => crate::foreign::ext4(seed),
        "derive" => crate::derive::derive(seed),
        "blocs" => crate::blocs::blocs(seed),
        "sealed" => sealed(seed),
        _ => panic!("cible inconnue : {name}"),
    }
}

/// Périphérique qui compte ses lectures.
pub struct Counting<'a> {
    inner: &'a MemDevice,
    reads: AtomicU64,
}

impl<'a> Counting<'a> {
    /// Compte les lectures de `inner`.
    #[must_use]
    pub const fn new(inner: &'a MemDevice) -> Self {
        Self {
            inner,
            reads: AtomicU64::new(0),
        }
    }
    /// Lectures faites.
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }
}

impl BlockDevice for Counting<'_> {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read_block(index, buf)
    }
}

/// Image saine construite depuis une arborescence aléatoire.
#[must_use]
pub fn sample_image(rng: &mut Rng, objects: usize, large: bool) -> (Dir, MemDevice) {
    let mut tree = forest::tree(rng, objects, 3, large);
    // Une fois sur six : nœuds internes de dossier, et parfois un arbre
    // d'étendues (assez souvent pour que les greffes de la mutation
    // structurelle laissent à chaque genre sa part).
    if rng.one_in(6) {
        let n = 40 + rng.index(120);
        let big = rng.one_in(3);
        forest::widen(rng, &mut tree, n, big);
    }
    let total = forest::blocks_needed(&tree);
    let mut dev = MemDevice::new(total);
    build(
        &mut dev,
        &tree,
        &BuildOptions {
            total_blocks: total,
            uuid: [7; 16],
            time: 1_000,
            reserved_blocks: None,
        },
    )
    .expect("construction");
    (tree, dev)
}

fn label(e: &Error) -> String {
    match e {
        Error::Corrupted { reason, .. } => format!("Corrupted({reason:?})"),
        other => format!("{other:?}"),
    }
}

/// Image mutée : jamais de panique, travail borné, mutation stricte
/// détectée.
fn image(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let (tree, mut dev) = sample_image(&mut rng, 30, false);
    let layout = Layout::of(&dev);
    let next = Filesystem::mount(&dev).map_or(16, |fs| fs.superblock().next_object);
    let m = mutate(&mut rng, &mut dev, &layout, next);
    let (label, detected) = inspect(&dev, &tree);
    if m.changed && (m.field.strict || !m.fixup) {
        assert!(
            detected,
            "mutation non détectée : {:?} au bloc {} (sommes recalculées : {})",
            m.field, m.block, m.fixup
        );
    }
    Outcome {
        label,
        field: Some(field_name(&m.field)),
        detected,
    }
}

/// Image chiffrée mutée (0.19.0) : montée et vérifiée sans clé, puis lue
/// entière une fois déverrouillée par la clé de secours ; jamais de
/// panique, travail borné, mutation stricte détectée. L'image de base
/// (une activation, donc un Argon2id) est faite une fois par processus.
fn sealed(seed: u64) -> Outcome {
    static BASE: OnceLock<(MemDevice, [u8; 32])> = OnceLock::new();
    let (base, key) = BASE.get_or_init(|| crate::chiffre::encrypted_image(&mut Rng::new(0x5EA1)));
    let mut rng = Rng::new(seed);
    let mut dev = base.clone();
    let layout = Layout::of(&dev);
    let next = Filesystem::mount(&dev).map_or(16, |fs| fs.superblock().next_object);
    let m = mutate(&mut rng, &mut dev, &layout, next);
    // Sans clé : montage, vérification et liste de la racine bornés.
    let (mut issue, mut detected) = inspect(&dev, &Dir::new());
    if let Ok(mut fs) = Filesystem::mount(&dev) {
        let opened = fs.unlock(Secret::Recovery(key));
        let read = opened.and_then(|()| crate::vectors::try_listing(&fs));
        if let Err(e) = read {
            detected = true;
            if issue == "accepted" {
                issue = format!("unlocked:{}", label(&e));
            }
        }
    }
    if m.changed && (m.field.strict || !m.fixup) {
        assert!(
            detected,
            "mutation non détectée (chiffré) : {:?} au bloc {} (sommes recalculées : {})",
            m.field, m.block, m.fixup
        );
    }
    Outcome {
        label: issue,
        field: Some(field_name(&m.field)),
        detected,
    }
}

fn field_name(f: &Field) -> &'static str {
    f.name
}

/// Monte, vérifie et lit tout ; rend l'issue et si quelque chose a été
/// détecté. Vérifie que chaque opération lit au plus son budget.
#[must_use]
pub fn inspect(dev: &MemDevice, tree: &Dir) -> (String, bool) {
    let counting = Counting::new(dev);
    let fs = match Filesystem::mount(&counting) {
        Ok(fs) => fs,
        Err(e) => return (format!("mount:{}", label(&e)), true),
    };
    // Deux primaires, puis deux miroirs par taille annoncée (au plus deux).
    assert!(
        counting.reads() <= 6,
        "montage : {} lectures",
        counting.reads()
    );
    let total = dev.block_count_u64();
    let mut detected = fs.report().disagreement
        || fs
            .report()
            .copies
            .iter()
            .any(|c| matches!(c, CopyState::Invalid(_) | CopyState::Io));
    let limits = CheckLimits {
        max_memory: 1 << 28,
        max_errors: 8,
        ..CheckLimits::default()
    };
    let before = counting.reads();
    let r = check(&fs, &limits);
    let used = counting.reads() - before;
    // Travail et mémoire bornés par la taille du volume, quoi qu'il dise.
    assert!(used <= 2 * total + 4096, "check : {used} lectures");
    assert_eq!(used, r.blocks_read, "check : lectures non débitées");
    let bound = memory_bound(total, r.used_blocks, r.objects, r.directories, MAX_DOMAINS);
    assert!(r.memory <= bound, "check : {} octets > {bound}", r.memory);
    let mut first = r.errors.first().map(label);
    detected |= !r.errors.is_empty();
    // Lecture de tout ce que l'arborescence d'origine contient.
    const OP_BUDGET: u64 = 4096;
    for (path, entry) in forest::flatten(tree) {
        let mut b = Budget::new(OP_BUDGET);
        let before = counting.reads();
        let res = fs.resolve(&path, &mut b).and_then(|(id, kind)| {
            if kind == ObjectKind::File {
                let mut buf = vec![0u8; 1 << 18];
                fs.read_at(id, 0, &mut buf, &mut b)
                    .map(|n| matches!(entry, Entry::File(c) if buf[..n] != c[..n.min(c.len())]))
            } else {
                fs.list(id, None, 64, &mut b).map(|_| false)
            }
        });
        let used = counting.reads() - before;
        assert!(used <= OP_BUDGET, "lecture de {path:?} : {used} lectures");
        assert_eq!(used, b.used(), "lectures non débitées");
        match res {
            Ok(differs) => detected |= differs,
            Err(e) => {
                detected = true;
                first.get_or_insert_with(|| label(&e));
            }
        }
    }
    let _ = fs.list(OBJ_ROOT, None, 1024, &mut Budget::new(OP_BUDGET));
    (first.unwrap_or_else(|| "accepted".into()), detected)
}

/// Superbloc : octets au hasard ou superbloc sain muté ; un superbloc
/// accepté se réencode à l'identique.
fn superblock(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let total = 64 + rng.below(1 << 20);
    let mut b: Block = [0; BLOCK_SIZE];
    if rng.one_in(8) {
        b.copy_from_slice(&rng.bytes(BLOCK_SIZE));
    } else {
        let (_, dev) = sample_image(&mut Rng::new(seed ^ 0x5A5A), 3, false);
        let p = positions(dev.block_count_u64())[1];
        b = *dev.block(p).unwrap();
        for _ in 0..1 + rng.index(3) {
            let i = if rng.one_in(2) {
                rng.index(160)
            } else {
                rng.index(BLOCK_SIZE)
            };
            b[i] = (rng.next_u64() >> 56) as u8;
        }
        if !rng.one_in(4) {
            let sum = ardoise_format::crc32c::crc32c(&b[..4088]);
            b[4088..].copy_from_slice(&u64::from(sum).to_le_bytes());
        }
        let n = dev.block_count_u64();
        return match Superblock::decode(&b, p, n) {
            Ok(s) => {
                assert_eq!(s.encode().unwrap(), b, "un superbloc, un encodage");
                Outcome::plain("accepted")
            }
            Err(e) => Outcome::plain(format!("{e:?}")),
        };
    }
    match Superblock::decode(&b, rng.below(total), total) {
        Ok(s) => {
            assert_eq!(s.encode().unwrap(), b);
            Outcome::plain("accepted")
        }
        Err(e) => Outcome::plain(format!("{e:?}")),
    }
}

/// Un bloc d'un genre donné, pris dans une image saine.
fn some_block(rng: &mut Rng, seed: u64, kinds: &[ItemKind]) -> Option<(ItemKind, Block)> {
    let (_, dev) = sample_image(&mut Rng::new(seed ^ 0xA5A5), 40, false);
    let layout = Layout::of(&dev);
    let items: Vec<_> = layout
        .items
        .values()
        .filter(|it| kinds.contains(&it.kind))
        .copied()
        .collect();
    if items.is_empty() {
        return None;
    }
    let it = rng.pick(&items);
    Some((it.kind, *dev.block(it.block).unwrap()))
}

fn scramble(rng: &mut Rng, b: &mut Block) {
    for _ in 0..1 + rng.index(4) {
        let i = if rng.one_in(2) {
            rng.index(256)
        } else {
            rng.index(BLOCK_SIZE)
        };
        b[i] = match rng.below(4) {
            0 => 0,
            1 => 0xFF,
            2 => b[i] ^ (1 << rng.below(8)),
            _ => (rng.next_u64() >> 56) as u8,
        };
    }
}

/// Nœud d'objet muté : jamais de panique ; accepté → réencodé à l'identique.
fn node(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let Some((_, mut b)) = some_block(
        &mut rng,
        seed,
        &[ItemKind::ObjectNode, ItemKind::DomainNode],
    ) else {
        return Outcome::plain("empty");
    };
    if rng.one_in(16) {
        b.copy_from_slice(&rng.bytes(BLOCK_SIZE));
    } else {
        scramble(&mut rng, &mut b);
    }
    match ObjectNode::decode(&b) {
        Ok(n) => {
            assert_eq!(n.encode().unwrap(), b, "un nœud, un encodage");
            Outcome::plain("accepted")
        }
        Err(e) => Outcome::plain(format!("{e:?}")),
    }
}

/// Nœud d'arbre B+ muté (étendues ou dossier).
fn tree_node(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let Some((kind, mut b)) =
        some_block(&mut rng, seed, &[ItemKind::DirTree, ItemKind::ExtentTree])
    else {
        return Outcome::plain("empty");
    };
    scramble(&mut rng, &mut b);
    let res = if kind == ItemKind::DirTree {
        DirNode::decode(&b).map(|(h, n)| {
            assert_eq!(n.encode(h.object, h.generation, h.level).unwrap(), b);
        })
    } else {
        ExtentNode::decode(&b).map(|(h, n)| {
            assert_eq!(n.encode(h.object, h.generation, h.level).unwrap(), b);
        })
    };
    match res {
        Ok(()) => Outcome::plain("accepted"),
        Err(e) => Outcome::plain(format!("{e:?}")),
    }
}

/// Aller-retour : arborescence aléatoire → image → lecture identique,
/// vérification sans erreur.
fn roundtrip(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let large = rng.one_in(64);
    let (tree, dev) = sample_image(&mut rng, 60, large);
    let fs = Filesystem::mount(&dev).expect("montage");
    let r = check(&fs, &CheckLimits::default());
    assert!(r.errors.is_empty(), "image saine refusée : {:?}", r.errors);
    let flat = forest::flatten(&tree);
    let files = flat
        .iter()
        .filter(|(_, e)| matches!(e, Entry::File(_)))
        .count();
    assert_eq!(r.files as usize, files);
    for (path, entry) in &flat {
        let mut b = Budget::new(1 << 20);
        let (id, kind) = fs.resolve(path, &mut b).expect("chemin");
        match entry {
            Entry::File(c) => {
                assert_eq!(kind, ObjectKind::File);
                let mut buf = vec![0u8; c.len() + 1];
                let n = fs.read_at(id, 0, &mut buf, &mut b).expect("lecture");
                assert_eq!(&buf[..n], c.as_slice(), "{path:?}");
            }
            Entry::Dir(d) => {
                assert_eq!(kind, ObjectKind::Directory);
                let names: Vec<Vec<u8>> = fs
                    .list(id, None, 1024, &mut b)
                    .expect("liste")
                    .into_iter()
                    .map(|e| e.name)
                    .collect();
                let want: Vec<Vec<u8>> = d.entries.keys().cloned().collect();
                assert_eq!(names, want);
            }
            // Le banc ne construit qu'en mémoire.
            Entry::Stream { .. } => unreachable!("contenu en flux dans le banc"),
        }
    }
    Outcome::plain(if large { "large" } else { "ok" })
}

/// Écriture contre le modèle de référence : opérations et lots tirés au
/// sort sur un volume neuf, parfois minuscule ; chaque verdict, chaque
/// contenu et chaque génération validée sont comparés au modèle (le banc
/// panique à la première divergence).
fn write(seed: u64) -> Outcome {
    let mut rng = world::Rng(seed | 1);
    let blocks = rng.pick(&[64u64, 96, 256, 1024]);
    let mut w = World::new(world::empty(blocks));
    if rng.below(2) == 0 {
        w.quota(8 + rng.below(40));
    }
    for _ in 0..40 {
        w.random(&mut rng);
        if rng.below(5) == 0 {
            w.sync();
        }
    }
    w.same();
    w.sync();
    Outcome::plain(if w.refused > 0 { "refused" } else { "accepted" })
}

/// Écriture sur une image mutée : le montage en écriture, les opérations,
/// la validation et la vérification de surface répondent ou refusent, sans
/// jamais paniquer ; un volume passé en lecture seule refuse tout.
fn write_hostile(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let (_, mut dev) = sample_image(&mut rng, 20, false);
    let layout = Layout::of(&dev);
    let next = Filesystem::mount(&dev).map_or(16, |fs| fs.superblock().next_object);
    mutate(&mut rng, &mut dev, &layout, next);
    let mut w = match FsWriter::mount(dev, WriteOptions::default()) {
        Ok(w) => w,
        Err(e) => return Outcome::plain(format!("mount:{}", label(&e))),
    };
    let budget = || Budget::new(1 << 16);
    let names = w.list(OBJ_ROOT, None, 8, &mut budget()).unwrap_or_default();
    let mut errors = 0u32;
    for i in 0..12u64 {
        let id = 16 + rng.below(next.saturating_sub(15).max(1));
        let entry = (!names.is_empty()).then(|| names[rng.index(names.len())].clone());
        let name = entry.as_ref().map_or(b"neuf".as_slice(), |e| &e.name);
        let fresh = [b'n', b'0' + (i % 10) as u8];
        let r = match rng.below(7) {
            0 => w
                .create(OBJ_ROOT, &fresh, ObjectKind::File, &mut budget())
                .map(drop),
            1 => w.write_at(id, rng.below(200_000), &rng.bytes(5000), &mut budget()),
            2 => w.truncate(id, rng.below(100_000), &mut budget()),
            3 => w.remove(OBJ_ROOT, name, &mut budget()),
            4 => w.rename((OBJ_ROOT, name), (id, &fresh), true, &mut budget()),
            5 => w.apply(
                &[
                    Op::CreateDir {
                        dir: id,
                        name: &fresh,
                    },
                    Op::Truncate { id, size: 1 },
                    Op::Remove {
                        dir: OBJ_ROOT,
                        name,
                    },
                ],
                &mut budget(),
            ),
            _ => w.sync().map(drop),
        };
        errors += u32::from(r.is_err());
    }
    let synced = w.sync();
    let mut cursor = ScrubCursor::default();
    for _ in 0..64 {
        if w.scrub_step(&mut cursor).done {
            break;
        }
    }
    if w.read_only() {
        assert_eq!(w.sync().err(), Some(Error::ReadOnly));
        return Outcome::plain("read-only");
    }
    Outcome::plain(match (synced.is_ok(), errors) {
        (true, 0) => "accepted",
        (true, _) => "refusals",
        (false, _) => "sync-refused",
    })
}
