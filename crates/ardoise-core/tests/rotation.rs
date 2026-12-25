//! Ce qu'une rotation de clé laisse sur le disque, et ce qu'elle répond
//! quand le disque la trahit en route (audit du 2026-12-24, constats A6
//! et A7).
//!
//! Aucune clé ni phrase réelle : `common::chiffre`.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Error, Filesystem, FsWriter, IoError, MemDevice, Old, Secret,
    WriteOptions,
};
use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    BLOCK_SIZE, Block, BlockKind, NodeContent, OBJ_KEYS, OBJ_ROOT, ObjectNode, RADIX_FANOUT,
    Superblock, encode_radix, positions, radix_entry,
};
use common::chiffre::*;
use common::forge::node;

/// L'image `dev` où seule la copie de superbloc du bloc `keep` reste.
fn only(dev: &MemDevice, keep: u64) -> MemDevice {
    let mut out = dev.clone();
    for at in positions(dev.block_count()) {
        if at != keep {
            *out.block_mut(at).unwrap() = [0; BLOCK_SIZE];
        }
    }
    out
}

/// La table des clés telle qu'elle est rangée (en ligne, objet 4).
fn key_table(dev: &MemDevice) -> Vec<u8> {
    match node(dev, OBJ_KEYS).content {
        NodeContent::Inline(bytes) => bytes,
        other => panic!("table des clés hors ligne : {other:?}"),
    }
}

/// Les blocs de données du fichier `id` (rangé par étendues).
fn data_blocks(dev: &MemDevice, id: u64) -> Vec<Block> {
    let NodeContent::Extents(extents) = node(dev, id).content else {
        panic!("fichier attendu en étendues");
    };
    extents
        .iter()
        .flat_map(|e| e.physical..e.physical + u64::from(e.length))
        .map(|at| *dev.block(at).unwrap())
        .collect()
}

/// `phrase` ouvre-t-elle l'une des copies de superbloc de `dev`, prise
/// seule ? C'est ce que fait qui tient une image du disque.
fn opens_some_copy(dev: &MemDevice, phrase: &[u8]) -> bool {
    positions(dev.block_count()).iter().any(|&at| {
        Filesystem::mount(only(dev, at))
            .is_ok_and(|mut fs| fs.unlock(Secret::Passphrase(phrase)).is_ok())
    })
}

/// Aucune copie de superbloc n'est restée à la génération `before` ou à
/// une plus ancienne : la seconde génération de l'opération de clés a
/// remplacé le superbloc qui désignait l'ancienne table.
fn no_copy_from_before(dev: &MemDevice, before: u64) {
    for at in positions(dev.block_count()) {
        let generation = ardoise_format::claimed_generation(dev.block(at).unwrap());
        assert!(
            generation.is_some_and(|g| g > before),
            "copie du bloc {at} : génération {generation:?}, celle d'avant était {before}"
        );
    }
}

/// Un volume chiffré, un fichier privé de quelques blocs, validé.
fn volume() -> (FsWriter<MemDevice>, u64) {
    let mut v = activated();
    let big = put(&mut v.w, v.prive, b"gros", &witness(7, 3 * BLOCK_SIZE));
    put(&mut v.w, v.prive, b"x", b"petit secret");
    v.w.sync().unwrap();
    (v.w, big)
}

/// A6 : après la rotation, l'ancienne phrase n'ouvre plus aucune copie de
/// superbloc restée sur le disque, et ni l'ancienne table des clés ni les
/// anciens chiffrés ne se retrouvent dans l'image.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn after_a_rotation_the_old_phrase_opens_nothing_left_on_the_disk() {
    let (mut w, big) = volume();
    let before = w.into_device();
    let old_table = key_table(&before);
    let old_data = data_blocks(&before, big);
    assert!(opens_some_copy(&before, PHRASE));
    w = mount(before, 21);
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    let before_generation = w.committed().superblock().generation;
    let (_, left) = w.rotate(PHRASE, OTHER).unwrap();
    assert_eq!(left, Old::Erased);
    assert!(!w.read_only());
    let after = w.into_device();
    no_copy_from_before(&after, before_generation);
    assert!(opens_some_copy(&after, OTHER));
    assert!(
        !opens_some_copy(&after, PHRASE),
        "une copie de superbloc d'avant la rotation s'ouvre encore avec l'ancienne phrase"
    );
    let bytes = image(&after);
    assert!(
        !contains(&bytes, &old_table[..128]),
        "l'ancienne table des clés est encore sur le disque"
    );
    for block in &old_data {
        assert!(
            !contains(&bytes, block),
            "un ancien bloc chiffré est encore sur le disque"
        );
    }
}

/// A6, pour le changement de phrase : la clé maîtresse ne change pas, donc
/// l'ancien emplacement, s'il restait lisible, ouvrirait tout.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn after_a_passphrase_change_the_old_slot_is_gone_from_the_disk() {
    let (mut w, _) = volume();
    let before = w.into_device();
    let old_table = key_table(&before);
    w = mount(before, 22);
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    let before_generation = w.committed().superblock().generation;
    assert_eq!(w.change_passphrase(PHRASE, OTHER), Ok(Old::Erased));
    assert!(!w.read_only());
    let after = w.into_device();
    no_copy_from_before(&after, before_generation);
    assert!(opens_some_copy(&after, OTHER));
    assert!(!opens_some_copy(&after, PHRASE));
    assert!(
        !contains(&image(&after), &old_table[..128]),
        "l'ancien emplacement de la phrase est encore sur le disque"
    );
}

/// Disque à cache, qui refuse quand on le lui demande : `seen` est ce que
/// l'hôte relit, `kept` ce qui survit à une coupure (l'état du dernier
/// vidage accepté). Les écritures et les vidages sont comptés ensemble ;
/// ceux de rang `from..from + len` sont refusés.
struct Cached {
    seen: MemDevice,
    kept: MemDevice,
    ops: Rc<Cell<u32>>,
    from: u32,
    len: u32,
}

impl Cached {
    fn op(&self) -> Result<(), IoError> {
        let n = self.ops.get();
        self.ops.set(n + 1);
        if n >= self.from && n - self.from < self.len {
            Err(IoError)
        } else {
            Ok(())
        }
    }
}

impl BlockDevice for Cached {
    fn block_count(&self) -> u64 {
        self.seen.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.seen.read_block(index, buf)
    }
}

impl BlockDeviceMut for Cached {
    fn write_block(&mut self, index: u64, buf: &Block) -> Result<(), IoError> {
        self.op()?;
        self.seen.write_block(index, buf)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.op()?;
        self.kept = self.seen.clone();
        Ok(())
    }
}

/// L'opération de clés essayée : rotation, ou changement de phrase.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Rotation,
    Change,
}

/// Ce que l'opération a répondu : la clé de secours rendue (rotation) et
/// ce qu'il reste de l'ancien secret.
type Answer = Result<(Option<[u8; 32]>, Old), Error>;

/// Monte `base` sur un disque qui refuse les opérations `from..from+len`
/// (comptées depuis le montage), et y fait l'opération `kind`. Rend le
/// nombre d'opérations demandées au disque, la réponse et le moteur.
fn attempt(base: &MemDevice, kind: Kind, from: u32, len: u32) -> (u32, Answer, FsWriter<Cached>) {
    let ops = Rc::new(Cell::new(0));
    let dev = Cached {
        seen: base.clone(),
        kept: base.clone(),
        ops: Rc::clone(&ops),
        from,
        len,
    };
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(source(23).0).unwrap();
    let r = match kind {
        Kind::Rotation => w.rotate(PHRASE, OTHER).map(|(key, left)| (Some(key), left)),
        Kind::Change => w.change_passphrase(PHRASE, OTHER).map(|left| (None, left)),
    };
    (ops.get(), r, w)
}

/// Les ouvertures déjà essayées, par table des clés montée et par
/// phrase : la dérivation (Argon2id, 64 Mio) ne dépend que d'elles, et la
/// même table revient d'un cas à l'autre (l'aléa des essais est fixe).
#[derive(Default)]
struct Openings(BTreeMap<(Vec<u8>, bool), bool>);

impl Openings {
    /// (l'ancienne phrase ouvre, la nouvelle ouvre) l'image `dev`, telle
    /// qu'un démarrage la monterait.
    fn of(&mut self, dev: &MemDevice) -> (bool, bool) {
        let table = key_table(dev);
        let mut open = |new: bool| {
            *self.0.entry((table.clone(), new)).or_insert_with(|| {
                let phrase = if new { OTHER } else { PHRASE };
                Filesystem::mount(dev.clone())
                    .unwrap()
                    .unlock(Secret::Passphrase(phrase))
                    .is_ok()
            })
        };
        (open(false), open(true))
    }
}

/// Ce qu'un cas du balayage doit tenir, quel que soit le refus.
fn judge(
    what: &str,
    old_table: &[u8],
    r: &Answer,
    mut w: FsWriter<Cached>,
    openings: &mut Openings,
) {
    // Le moteur vivant, reverrouillé : il attend le secret que l'image
    // relue attend (relecture de la 0.22.0, M1, point 4).
    let live = w.lock().is_ok().then(|| {
        let old = w.unlock(Secret::Passphrase(PHRASE)).is_ok();
        let _ = w.lock();
        (old, w.unlock(Secret::Passphrase(OTHER)).is_ok())
    });
    let dev = w.into_device();
    let seen = openings.of(&dev.seen);
    let kept = openings.of(&dev.kept);
    for (name, opens) in [("relue", seen), ("après coupure", kept)] {
        assert_ne!(
            opens.0, opens.1,
            "{what} : l'image {name} doit s'ouvrir avec exactement un secret (ancien, neuf) = {opens:?}"
        );
    }
    assert_eq!(
        live,
        Some(seen),
        "{what} : le moteur vivant et l'image relue"
    );
    match r {
        // Incertaine : l'un ou l'autre ; la clé de secours rendue ouvre là
        // où la phrase neuve ouvre.
        Ok((Some(key), Old::Unsettled)) => {
            for (img, opens) in [(&dev.seen, seen), (&dev.kept, kept)] {
                let mut fs = Filesystem::mount(img.clone()).unwrap();
                assert_eq!(fs.unlock(Secret::Recovery(key)).is_ok(), opens.1, "{what}");
            }
        }
        Ok((None, Old::Unsettled)) => panic!("{what} : un changement de phrase rend une erreur"),
        Ok((key, left)) => {
            // Une réussite annoncée tient après une coupure : la phrase
            // neuve ouvre, l'ancienne jamais, la clé de secours rendue
            // ouvre.
            assert_eq!(seen, (false, true), "{what}");
            assert_eq!(
                kept,
                (false, true),
                "{what} : réussite annoncée, puis coupure"
            );
            if let Some(key) = key {
                for img in [&dev.seen, &dev.kept] {
                    Filesystem::mount(img.clone())
                        .unwrap()
                        .unlock(Secret::Recovery(key))
                        .unwrap_or_else(|e| panic!("{what} : clé de secours rendue : {e:?}"));
                }
            }
            if *left == Old::Erased {
                for img in [&dev.seen, &dev.kept] {
                    assert!(
                        !contains(&image(img), &old_table[..128]),
                        "{what} : effacement annoncé, l'ancienne table est encore sur le disque"
                    );
                }
            }
        }
        Err(Error::Unsettled) => {}
        Err(_) => {
            assert_eq!(seen, (true, false), "{what} : refusée, donc non faite");
            assert_eq!(kept, (true, false), "{what} : refusée, donc non faite");
        }
    }
    // Le montage suivant reprend l'effacement manqué : dès que la table
    // neuve est celle du volume, l'ancienne n'est plus nulle part.
    for (name, img) in [("relue", dev.seen), ("après coupure", dev.kept)] {
        let w = FsWriter::mount(img, WriteOptions::default()).unwrap();
        let found = w.old_keys();
        let img = w.into_device();
        if key_table(&img) != old_table {
            assert!(
                !contains(&image(&img), &old_table[..128]),
                "{what} : image {name} remontée ({found:?}), l'ancienne table est encore là"
            );
        }
    }
}

/// Le balayage : chaque écriture et chaque vidage de l'opération refusé
/// à son tour — une fois (`len` 1), ou pour toujours à partir de là (ce
/// qui vaut une coupure de courant à ce point : `kept` est alors l'image
/// qui reste si rien du cache n'a tenu, `seen` celle qui reste si tout a
/// tenu).
fn sweep(kind: Kind) {
    let base = volume().0.into_device();
    let old_table = key_table(&base);
    let mut openings = Openings::default();
    let (start, _, _) = attempt(&base, kind, u32::MAX, 0);
    let mounted = {
        let ops = Rc::new(Cell::new(0));
        let dev = Cached {
            seen: base.clone(),
            kept: base.clone(),
            ops: Rc::clone(&ops),
            from: u32::MAX,
            len: 0,
        };
        drop(FsWriter::mount(dev, WriteOptions::default()).unwrap());
        ops.get()
    };
    assert_eq!(mounted, 0, "un montage ordinaire n'écrit rien");
    let (total, r, w) = attempt(&base, kind, u32::MAX, 0);
    assert_eq!(total, start);
    assert_eq!(r.as_ref().map(|(_, left)| *left), Ok(Old::Erased));
    assert!(!w.read_only());
    judge("sans refus", &old_table, &r, w, &mut openings);
    let mut seen = BTreeMap::new();
    // Sous Miri l'essai est ignoré (Argon2id) ; le pas n'est donc pas réglé.
    for len in [1, u32::MAX] {
        for from in 0..total {
            let (_, r, w) = attempt(&base, kind, from, len);
            let what = format!(
                "{kind:?}, refus {} à l'opération {from} sur {total} : {:?}",
                if len == 1 { "unique" } else { "définitif" },
                r.as_ref().map(|(_, left)| *left)
            );
            assert!(w.read_only(), "{what} : le disque a refusé");
            *seen
                .entry(match &r {
                    Ok((_, Old::Erased)) => "faite, effacée",
                    Ok((_, Old::Left)) => "faite, non effacée",
                    Ok((_, Old::Unsettled)) | Err(Error::Unsettled) => "incertaine",
                    Err(_) => "non faite",
                })
                .or_insert(0u32) += 1;
            judge(&what, &old_table, &r, w, &mut openings);
        }
    }
    // Le balayage a bien traversé les quatre réponses possibles.
    for answer in [
        "faite, effacée",
        "faite, non effacée",
        "incertaine",
        "non faite",
    ] {
        assert!(
            seen.contains_key(answer),
            "{kind:?} : jamais « {answer} » : {seen:?}"
        );
    }
}

/// Relecture de la 0.22.0, M1 : la rotation, à chaque refus du disque.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_the_disk_refuses_anywhere_leaves_one_secret_and_a_true_answer() {
    sweep(Kind::Rotation);
}

/// Relecture de la 0.22.0, M1 : le changement de phrase, de même.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_passphrase_change_the_disk_refuses_anywhere_leaves_one_secret_and_a_true_answer() {
    sweep(Kind::Change);
}

/// Les opérations du disque dont le refus (définitif, à partir de là)
/// donne `wanted`.
fn refusals(base: &MemDevice, kind: Kind, wanted: &Answer) -> Vec<u32> {
    let (total, _, _) = attempt(base, kind, u32::MAX, 0);
    (0..total)
        .filter(|&from| {
            let (_, r, _) = attempt(base, kind, from, u32::MAX);
            r.map(|(_, left)| left) == wanted.map(|(_, left)| left)
        })
        .collect()
}

/// Relecture de la 0.22.0, M1, point 2 : l'ancienne table qu'une
/// opération de clés n'a pas pu effacer ne dure pas — le montage suivant
/// l'efface, le dit ([`FsWriter::old_keys`]), et celui d'après ne trouve
/// plus rien.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_old_key_table_left_behind_is_erased_at_the_next_mount_and_said() {
    let base = volume().0.into_device();
    let old_table = key_table(&base);
    let left = refusals(&base, Kind::Change, &Ok((None, Old::Left)));
    let mut resumed = 0;
    for from in left {
        let (_, r, w) = attempt(&base, Kind::Change, from, u32::MAX);
        assert_eq!(r, Ok((None, Old::Left)));
        let img = w.into_device().kept;
        // « Non effacée » se dit aussi quand la table est déjà à zéro et
        // qu'un bloc libéré ne l'est pas : il n'y a alors rien à reprendre.
        let there = contains(&image(&img), &old_table[..128]);
        let w = FsWriter::mount(img, WriteOptions::default()).unwrap();
        assert_eq!(w.old_keys(), there.then_some(Old::Erased), "refus {from}");
        assert!(!w.read_only());
        let generation = w.committed().superblock().generation;
        let img = w.into_device();
        assert!(!contains(&image(&img), &old_table[..128]), "refus {from}");
        if there {
            resumed += 1;
            no_copy_from_before(&img, generation - 2);
        }
        let w = FsWriter::mount(img, WriteOptions::default()).unwrap();
        assert_eq!(w.old_keys(), None, "refus {from} : second montage");
        assert_eq!(w.committed().superblock().generation, generation);
    }
    assert!(resumed > 0, "aucun cas où l'ancienne table reste");
}

/// Un volume en lecture seule (disque qui ne garde pas ses écritures) :
/// l'ancienne table trouvée au montage n'est pas effacée, et c'est dit.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn an_old_key_table_found_on_a_disk_that_refuses_is_said_left() {
    let base = volume().0.into_device();
    let old_table = key_table(&base);
    // Le premier refus qui laisse l'opération faite est celui de la mise
    // à zéro de la table.
    let from = refusals(&base, Kind::Change, &Ok((None, Old::Left)))[0];
    let (_, _, w) = attempt(&base, Kind::Change, from, u32::MAX);
    let img = w.into_device().kept;
    assert!(contains(&image(&img), &old_table[..128]));
    let dev = Cached {
        seen: img.clone(),
        kept: img,
        ops: Rc::new(Cell::new(0)),
        from: 0,
        len: u32::MAX,
    };
    let w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    assert_eq!(w.old_keys(), Some(Old::Left));
    assert!(w.read_only());
    assert!(contains(&image(&w.into_device().seen), &old_table[..128]));
}

/// Un volume ordinaire, et un volume dont les clés viennent de changer
/// sans incident : le montage n'y trouve rien et n'écrit rien.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_mount_finds_no_old_key_table_on_a_healthy_volume() {
    let (mut w, _) = volume();
    assert_eq!(w.old_keys(), None);
    w.change_passphrase(PHRASE, OTHER).unwrap();
    w.rotate(OTHER, PHRASE).unwrap();
    let before = image(&w.into_device());
    let w = FsWriter::mount(MemDevice::from_bytes(&before), WriteOptions::default()).unwrap();
    assert_eq!(w.old_keys(), None);
    assert_eq!(image(&w.into_device()), before);
}

/// Disque qui refuse une écriture de superbloc, ou le vidage qui la suit,
/// quand on le lui demande : une fois (`once`), ou pour de bon.
struct Treacherous {
    inner: MemDevice,
    /// Écritures de superbloc encore acceptées ; `None` : toutes.
    superblocks: Rc<Cell<Option<u32>>>,
    /// Vidages encore acceptés ; `None` : tous.
    flushes: Rc<Cell<Option<u32>>>,
    /// Un seul refus, puis tout est accepté.
    once: Rc<Cell<bool>>,
    /// Ce que rend la relecture d'un superbloc.
    reread: Rc<Cell<Reread>>,
}

/// La relecture d'un superbloc : fidèle, refusée, ou un **autre**
/// superbloc valide de la même génération (disque hostile).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reread {
    Faithful,
    Refused,
    Forged,
}

impl Treacherous {
    fn spend(&self, left: &Cell<Option<u32>>) -> Result<(), IoError> {
        match left.get() {
            None => Ok(()),
            Some(0) => {
                if self.once.get() {
                    left.set(None);
                }
                Err(IoError)
            }
            Some(n) => {
                left.set(Some(n - 1));
                Ok(())
            }
        }
    }
}

impl BlockDevice for Treacherous {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.inner.read_block(index, buf)?;
        if !positions(self.inner.block_count()).contains(&index) {
            return Ok(());
        }
        match self.reread.get() {
            Reread::Faithful => Ok(()),
            Reread::Refused => Err(IoError),
            Reread::Forged => {
                let blocks = self.inner.block_count();
                if let Ok(mut sb) = Superblock::decode(buf, index, blocks) {
                    sb.commit_time += 1;
                    *buf = sb.encode().unwrap();
                }
                Ok(())
            }
        }
    }
}

impl BlockDeviceMut for Treacherous {
    fn write_block(&mut self, index: u64, buf: &Block) -> Result<(), IoError> {
        if positions(self.inner.block_count()).contains(&index) {
            self.spend(&self.superblocks)?;
        }
        self.inner.write_block(index, buf)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.spend(&self.flushes)?;
        self.inner.flush()
    }
}

struct Trap {
    w: FsWriter<Treacherous>,
    superblocks: Rc<Cell<Option<u32>>>,
    flushes: Rc<Cell<Option<u32>>>,
    once: Rc<Cell<bool>>,
    reread: Rc<Cell<Reread>>,
    old_table: Vec<u8>,
    big: u64,
}

fn trapped() -> Trap {
    let (w, big) = volume();
    let reread = Rc::new(Cell::new(Reread::Faithful));
    let superblocks = Rc::new(Cell::new(None));
    let flushes = Rc::new(Cell::new(None));
    let once = Rc::new(Cell::new(false));
    let inner = w.into_device();
    let old_table = key_table(&inner);
    let dev = Treacherous {
        inner,
        superblocks: Rc::clone(&superblocks),
        flushes: Rc::clone(&flushes),
        once: Rc::clone(&once),
        reread: Rc::clone(&reread),
    };
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(source(23).0).unwrap();
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    Trap {
        w,
        superblocks,
        flushes,
        once,
        reread,
        old_table,
        big,
    }
}

/// Ce qui ouvre le volume au démarrage suivant : (ancienne phrase,
/// nouvelle phrase).
fn next_boot(dev: &MemDevice) -> (bool, bool) {
    let open = |phrase: &[u8]| {
        Filesystem::mount(dev.clone())
            .unwrap()
            .unlock(Secret::Passphrase(phrase))
            .is_ok()
    };
    (open(PHRASE), open(OTHER))
}

/// A7 : le superbloc primaire de la rotation est écrit, son miroir refusé
/// une fois. C'est la nouvelle génération qui gagne : le miroir est
/// récrit, le vidage confirmé, la rotation dite faite avec sa clé de
/// secours, et l'ancien secret effacé (relecture de la 0.22.0, M1).
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_whose_mirror_fails_has_happened_and_says_so() {
    let mut t = trapped();
    t.once.set(true);
    t.superblocks.set(Some(1));
    let (recovery, left) =
        t.w.rotate(PHRASE, OTHER)
            .expect("la rotation est sur le disque : sa clé de secours doit être rendue");
    assert_eq!(left, Old::Erased);
    assert!(t.w.read_only(), "le disque a refusé une écriture");
    let dev = t.w.into_device().inner;
    assert_eq!(next_boot(&dev), (false, true));
    assert!(!opens_some_copy(&dev, PHRASE));
    assert!(!contains(&image(&dev), &t.old_table[..128]));
    let mut fs = Filesystem::mount(dev).unwrap();
    fs.unlock(Secret::Recovery(&recovery)).unwrap();
}

/// M1 : le miroir refusé pour de bon. Le primaire est lisible, rien ne
/// confirme qu'il tiendra : incertain, dit avec la clé de secours neuve.
/// Le moteur, lui, sert ce qu'un montage servirait : la phrase neuve.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_whose_mirror_is_refused_for_good_is_unsettled_and_gives_its_key() {
    let mut t = trapped();
    t.superblocks.set(Some(1));
    assert_eq!(
        t.w.rotate(PHRASE, OTHER).map(|(_, left)| left),
        Ok(Old::Unsettled)
    );
    assert!(t.w.read_only());
    t.w.lock().unwrap();
    assert_eq!(
        t.w.unlock(Secret::Passphrase(PHRASE)),
        Err(Error::BadSecret)
    );
    t.w.unlock(Secret::Passphrase(OTHER)).unwrap();
    let dev = t.w.into_device().inner;
    assert_eq!(next_boot(&dev), (false, true));
    // Rien n'a été effacé tant que rien n'est confirmé.
    assert!(contains(&image(&dev), &t.old_table[..128]));
}

/// A7 : le vidage final refusé une fois, les deux copies écrites : le
/// vidage est redemandé, confirmé, même réponse.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_whose_last_flush_fails_has_happened_and_says_so() {
    let mut t = trapped();
    // Le vidage d'avant les superblocs passe, celui d'après est refusé.
    t.once.set(true);
    t.flushes.set(Some(1));
    let r = t.w.rotate(PHRASE, OTHER);
    assert_eq!(r.map(|(_, left)| left), Ok(Old::Erased));
    assert_eq!(next_boot(&t.w.into_device().inner), (false, true));
    // Refusé pour de bon : incertain.
    let mut t = trapped();
    t.flushes.set(Some(1));
    assert_eq!(
        t.w.rotate(PHRASE, OTHER).map(|(_, left)| left),
        Ok(Old::Unsettled)
    );
}

/// A7, l'autre côté : le primaire lui-même refusé, rien n'a changé ; la
/// rotation est refusée et l'ancienne phrase ouvre encore.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_whose_first_superblock_fails_has_not_happened() {
    let mut t = trapped();
    t.superblocks.set(Some(0));
    let r = t.w.rotate(PHRASE, OTHER);
    assert_eq!(r.map(|_| ()), Err(Error::Io));
    // Le moteur garde les clés de la génération qu'il sert.
    t.w.lock().unwrap();
    t.w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    assert_eq!(next_boot(&t.w.into_device().inner), (true, false));
}

/// A7, pour le changement de phrase.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_passphrase_change_whose_mirror_fails_has_happened_and_says_so() {
    let mut t = trapped();
    t.once.set(true);
    t.superblocks.set(Some(1));
    assert_eq!(t.w.change_passphrase(PHRASE, OTHER), Ok(Old::Erased));
    let dev = t.w.into_device().inner;
    assert_eq!(next_boot(&dev), (false, true));
    assert!(!contains(&image(&dev), &t.old_table[..128]));
    let mut t = trapped();
    t.superblocks.set(Some(1));
    assert_eq!(t.w.change_passphrase(PHRASE, OTHER), Err(Error::Unsettled));
    let mut t = trapped();
    t.superblocks.set(Some(0));
    assert_eq!(t.w.change_passphrase(PHRASE, OTHER), Err(Error::Io));
    assert_eq!(next_boot(&t.w.into_device().inner), (true, false));
}

/// A6, quand le disque refuse pendant l'effacement : la rotation est
/// faite (clé de secours rendue, nouvelle phrase au démarrage suivant),
/// l'effacement non : c'est dit dans la réponse, et le moteur passe en
/// lecture seule.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_wipe_the_disk_refuses_leaves_the_rotation_done_and_the_engine_read_only() {
    let mut t = trapped();
    // Les deux vidages de la validation passent, celui de l'effacement non.
    t.flushes.set(Some(2));
    let r = t.w.rotate(PHRASE, OTHER);
    assert_eq!(r.map(|(_, left)| left), Ok(Old::Left));
    assert!(t.w.read_only());
    assert_eq!(next_boot(&t.w.into_device().inner), (false, true));
}

/// Seconde relecture, n4 : la rotation « non faite » laisse au moteur
/// vivant les clés de la génération qu'il sert — sans reverrouiller, un
/// fichier chiffré se lit encore.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_not_done_still_reads_the_files_with_the_keys_it_had() {
    let mut t = trapped();
    t.superblocks.set(Some(0));
    assert_eq!(t.w.rotate(PHRASE, OTHER).map(drop), Err(Error::Io));
    let mut out = vec![0; 3 * BLOCK_SIZE];
    let n =
        t.w.committed()
            .read_at(t.big, 0, &mut out, &mut budget())
            .unwrap();
    assert_eq!(out[..n], witness(7, 3 * BLOCK_SIZE));
}

/// Seconde relecture, n4 et n6 : le miroir refusé, puis un primaire qui ne
/// se relit pas, ou qui se relit autre que celui qui a été écrit. On ne
/// sait pas ce que le montage suivant prendra : incertain, jamais « non
/// faite » ni réussite, et rien de ce que le disque a inventé n'est
/// recopié au miroir.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_primary_that_does_not_read_back_as_written_is_unsettled() {
    for reread in [Reread::Refused, Reread::Forged] {
        for rotation in [false, true] {
            let mut t = trapped();
            let before = t.w.committed().superblock().generation;
            t.once.set(true);
            t.superblocks.set(Some(1));
            t.reread.set(reread);
            let r = if rotation {
                match t.w.rotate(PHRASE, OTHER) {
                    Ok((_, Old::Unsettled)) => Err(Error::Unsettled),
                    other => other.map(drop),
                }
            } else {
                t.w.change_passphrase(PHRASE, OTHER).map(drop)
            };
            assert_eq!(r, Err(Error::Unsettled), "{reread:?}");
            assert!(t.w.read_only());
            let dev = t.w.into_device().inner;
            let written = positions(dev.block_count())
                .into_iter()
                .filter(|&at| {
                    ardoise_format::claimed_generation(dev.block(at).unwrap()) == Some(before + 1)
                })
                .count();
            assert_eq!(written, 1, "{reread:?} : seul le primaire est posé");
            assert!(contains(&image(&dev), &t.old_table[..128]), "{reread:?}");
        }
    }
}

/// Les blocs de `dev` qui portent la table des clés `table`.
fn copies(dev: &MemDevice, table: &[u8]) -> Vec<u64> {
    (0..dev.block_count())
        .filter(|&at| contains(dev.block(at).unwrap(), &table[..128]))
        .collect()
}

/// Seconde relecture, N1 : plusieurs opérations de clés de suite, disque
/// sain. Après chacune, la table courante est dans **un seul** bloc du
/// disque, et celle de tous les secrets remplacés dans aucun : la seconde
/// génération n'en fait plus une copie que rien n'effacerait.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn key_operations_in_a_row_leave_no_copy_of_a_replaced_table() {
    const THIRD: &[u8] = b"troisieme phrase d'essai";
    for (first, second) in [
        (Kind::Change, Kind::Change),
        (Kind::Rotation, Kind::Change),
        (Kind::Change, Kind::Rotation),
        (Kind::Rotation, Kind::Rotation),
    ] {
        for remounted in [false, true] {
            let what = format!("{first:?} puis {second:?}, remonté : {remounted}");
            let (w, _) = volume();
            let mut w = mount(w.into_device(), 31);
            w.unlock(Secret::Passphrase(PHRASE)).unwrap();
            let mut replaced = Vec::new();
            let steps = [(first, PHRASE, OTHER), (second, OTHER, THIRD)];
            for (seed, (kind, current, new)) in steps.into_iter().enumerate() {
                let mut dev = w.into_device();
                replaced.push(key_table(&dev));
                w = mount(dev, 40 + seed as u64);
                w.unlock(Secret::Passphrase(current)).unwrap();
                let left = match kind {
                    Kind::Rotation => w.rotate(current, new).unwrap().1,
                    Kind::Change => w.change_passphrase(current, new).unwrap(),
                };
                assert_eq!(left, Old::Erased, "{what}");
                assert!(!w.read_only(), "{what}");
                dev = w.into_device();
                if remounted {
                    let w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
                    assert_eq!(w.old_keys(), None, "{what}");
                    dev = w.into_device();
                }
                assert_eq!(copies(&dev, &key_table(&dev)).len(), 1, "{what}");
                for old in &replaced {
                    assert_eq!(copies(&dev, old), [0; 0], "{what}");
                }
                assert!(opens_some_copy(&dev, new), "{what}");
                assert!(!opens_some_copy(&dev, current), "{what}");
                w = mount(dev, 50 + seed as u64);
            }
            // Et le volume vit : une validation ordinaire ensuite.
            w.unlock(Secret::Passphrase(THIRD)).unwrap();
            put(&mut w, OBJ_ROOT, b"vie", b"suite");
            w.sync().unwrap();
        }
    }
}

/// Un état du disque entre deux opérations : ce qu'un vidage a confirmé,
/// et les écritures restées dans son cache, dans l'ordre.
type State = (MemDevice, Vec<(u64, Block)>);

/// Disque à cache dont chaque écriture en cache peut survivre ou non à une
/// coupure, sans ordre entre elles. Retient son état après chaque
/// opération acceptée ; refuse à partir de l'opération `from`.
struct Loose {
    seen: MemDevice,
    kept: MemDevice,
    cache: Vec<(u64, Block)>,
    ops: Rc<Cell<u32>>,
    from: u32,
    len: u32,
    /// Au premier vidage refusé, les écritures en cache que ce masque ne
    /// retient pas (bit : rang dans le cache) sont perdues : le disque
    /// rend l'ancien contenu. `None` : rien ne se perd.
    survive: Option<u32>,
    states: Rc<RefCell<Vec<State>>>,
    /// Bloc dont la lecture est refusée.
    unreadable: Rc<Cell<Option<u64>>>,
}

impl Loose {
    fn new((kept, cache): State, from: u32) -> Self {
        let mut seen = kept.clone();
        for (at, block) in &cache {
            seen.write_block(*at, block).unwrap();
        }
        let states = Rc::new(RefCell::new(vec![(kept.clone(), cache.clone())]));
        Self {
            seen,
            kept,
            cache,
            ops: Rc::default(),
            from,
            len: u32::MAX,
            survive: None,
            states,
            unreadable: Rc::default(),
        }
    }

    fn op(&self) -> Result<(), IoError> {
        let n = self.ops.get();
        self.ops.set(n + 1);
        if n >= self.from && n - self.from < self.len {
            Err(IoError)
        } else {
            Ok(())
        }
    }

    fn state(self) -> State {
        (self.kept, self.cache)
    }
}

impl BlockDevice for Loose {
    fn block_count(&self) -> u64 {
        self.seen.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        if self.unreadable.get() == Some(index) {
            return Err(IoError);
        }
        self.seen.read_block(index, buf)
    }
}

impl BlockDeviceMut for Loose {
    fn write_block(&mut self, index: u64, buf: &Block) -> Result<(), IoError> {
        self.op()?;
        self.seen.write_block(index, buf)?;
        self.cache.push((index, *buf));
        self.states
            .borrow_mut()
            .push((self.kept.clone(), self.cache.clone()));
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        if let Err(e) = self.op() {
            if let Some(mask) = self.survive.take() {
                for (rank, (at, block)) in self.cache.drain(..).enumerate() {
                    if mask >> rank & 1 == 1 {
                        self.kept.write_block(at, &block).unwrap();
                    }
                }
                self.seen = self.kept.clone();
            }
            return Err(e);
        }
        self.kept = self.seen.clone();
        self.cache.clear();
        self.states
            .borrow_mut()
            .push((self.kept.clone(), Vec::new()));
        Ok(())
    }
}

/// Ce qu'une coupure peut laisser de `state` : chaque partie du cache
/// jusqu'à six écritures ; au-delà, chacune seule, chacune manquante,
/// aucune, toutes.
fn after_a_cut((kept, cache): &State) -> Vec<MemDevice> {
    let n = cache.len();
    let picks: Vec<Vec<bool>> = if n <= 6 {
        (0..1u32 << n)
            .map(|mask| (0..n).map(|i| mask >> i & 1 == 1).collect())
            .collect()
    } else {
        let one = |k: usize, v: bool| (0..n).map(|i| (i == k) == v).collect();
        (0..n)
            .flat_map(|k| [one(k, true), one(k, false)])
            .chain([vec![false; n], vec![true; n]])
            .collect()
    };
    picks
        .iter()
        .map(|pick| {
            let mut dev = kept.clone();
            for ((at, block), _) in cache.iter().zip(pick).filter(|(_, held)| **held) {
                dev.write_block(*at, block).unwrap();
            }
            dev
        })
        .collect()
}

/// (l'ancienne phrase ouvre, la nouvelle ouvre) ; retenu par superbloc
/// monté et par contenu des blocs `tables` (les deux tables des clés),
/// dont la dérivation dépend seulement.
#[derive(Default)]
struct Verdicts(BTreeMap<(u64, Vec<bool>), (bool, bool)>);

impl Verdicts {
    fn of(&mut self, dev: &MemDevice, tables: &[(u64, Vec<u8>)]) -> (bool, bool) {
        let Ok(fs) = Filesystem::mount(dev.clone()) else {
            return (false, false);
        };
        let there = tables
            .iter()
            .map(|(at, table)| contains(dev.block(*at).unwrap(), &table[..128]))
            .collect();
        *self
            .0
            .entry((fs.superblock().generation, there))
            .or_insert_with(|| {
                let open = |phrase: &[u8]| {
                    Filesystem::mount(dev.clone())
                        .is_ok_and(|mut fs| fs.unlock(Secret::Passphrase(phrase)).is_ok())
                };
                (open(PHRASE), open(OTHER))
            })
    }
}

/// Le changement de phrase sur un disque [`Loose`] : la réponse et le
/// disque.
fn change_on(base: &MemDevice, from: u32) -> (Result<Old, Error>, Loose) {
    let dev = Loose::new((base.clone(), Vec::new()), from);
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(source(23).0).unwrap();
    let r = w.change_passphrase(PHRASE, OTHER);
    (r, w.into_device())
}

/// Où est la table des clés de `dev`, et son contenu.
fn table_of(dev: &MemDevice) -> (u64, Vec<u8>) {
    let table = key_table(dev);
    (copies(dev, &table)[0], table)
}

/// Seconde relecture, N2 : à chaque point du changement de phrase, puis à
/// chaque point de la reprise au montage qui suit une issue incertaine ou
/// un effacement manqué (le cache du disque ayant survécu au
/// redémarrage), une coupure qui garde n'importe quelle partie des
/// écritures en cache laisse un volume qu'exactement un secret ouvre —
/// jamais aucun.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_cut_anywhere_in_a_key_change_or_its_resumption_leaves_exactly_one_secret() {
    let base = volume().0.into_device();
    let old = table_of(&base);
    // L'aléa diffère d'un passage à l'autre : la table neuve est celle du
    // passage, et les ouvertures se retiennent par passage.
    let check = |what: &str, new: &(u64, Vec<u8>), states: &[State]| {
        let tables = [old.clone(), new.clone()];
        let mut verdicts = Verdicts::default();
        for (step, state) in states.iter().enumerate() {
            for (cut, dev) in after_a_cut(state).iter().enumerate() {
                let opens = verdicts.of(dev, &tables);
                assert_ne!(
                    opens.0, opens.1,
                    "{what}, coupure après {step} opérations (cas {cut}) : (ancien, neuf) = {opens:?}"
                );
            }
        }
    };
    let (r, dev) = change_on(&base, u32::MAX);
    assert_eq!(r, Ok(Old::Erased));
    let total = dev.ops.get();
    check("changement", &table_of(&dev.seen), &dev.states.borrow());
    let mut resumed = BTreeMap::new();
    for from in 0..total {
        let (r, dev) = change_on(&base, from);
        if !matches!(r, Err(Error::Unsettled) | Ok(Old::Left)) {
            continue;
        }
        let new = table_of(&dev.seen);
        let again = Loose::new(dev.state(), u32::MAX);
        let states = Rc::clone(&again.states);
        let w = FsWriter::mount(again, WriteOptions::default()).unwrap();
        if w.old_keys().is_some() {
            *resumed.entry(format!("{r:?}")).or_insert(0u32) += 1;
        }
        let what = format!("reprise après {r:?} ({from})");
        check(&what, &new, &states.borrow());
        // La reprise menée au bout n'a rien laissé de l'ancienne table.
        let seen = w.into_device().seen;
        assert_eq!(copies(&seen, &old.1), [0; 0], "refus {from}");
        assert_eq!(copies(&seen, &new.1).len(), 1, "refus {from}");
    }
    assert_eq!(
        resumed.len(),
        2,
        "les deux reprises ont eu lieu : {resumed:?}"
    );
}

/// Seconde relecture, N2 : la reprise que le disque refuse avant d'avoir
/// confirmé la génération neuve n'efface rien.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_resumption_the_disk_does_not_confirm_erases_nothing() {
    let base = volume().0.into_device();
    let old_table = key_table(&base);
    let (total, _, _) = attempt(&base, Kind::Change, u32::MAX, 0);
    let state = (0..total)
        .map(|from| change_on(&base, from))
        .find(|(r, _)| *r == Err(Error::Unsettled))
        .map(|(_, dev)| dev.state())
        .unwrap();
    // Refusés tour à tour : la copie de la génération neuve, son vidage.
    for from in 0..2 {
        let dev = Loose::new(state.clone(), from);
        let w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
        assert_eq!(w.old_keys(), Some(Old::Left), "refus {from}");
        assert!(w.read_only());
        assert_eq!(copies(&w.into_device().seen, &old_table).len(), 1);
    }
}

/// Seconde relecture, n4 : l'ancienne table part la première, et son
/// vidage à elle est confirmé avant tout autre effacement.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn the_old_table_is_erased_first_and_flushed_alone() {
    let base = volume().0.into_device();
    let old = table_of(&base).0;
    let states = change_on(&base, u32::MAX).1.states;
    let states = states.borrow();
    let first = states
        .iter()
        .position(|(_, cache)| cache.iter().any(|(_, b)| *b == [0; BLOCK_SIZE]))
        .unwrap();
    assert_eq!(states[first].1.len(), 1);
    assert_eq!(states[first].1[0].0, old);
    let (kept, cache) = &states[first + 1];
    assert!(cache.is_empty(), "vidée aussitôt");
    assert_eq!(*kept.block(old).unwrap(), [0; BLOCK_SIZE]);
}

/// Seconde relecture, n1 : une lecture refusée pendant la reprise n'est
/// plus tue. Le bloc de l'ancienne table illisible : libre, il est mis à
/// zéro sans être lu. Le chemin qui y mène illisible : on ne sait pas, et
/// c'est dit ([`Old::Left`]) sans arrêter le volume ; relu au montage
/// suivant, l'effacement se fait.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_read_refused_during_the_resumption_is_never_silent() {
    let base = volume().0.into_device();
    let old = table_of(&base);
    let (total, _, _) = attempt(&base, Kind::Change, u32::MAX, 0);
    let img = (0..total)
        .map(|from| change_on(&base, from))
        .find(|(r, _)| *r == Ok(Old::Left))
        .map(|(_, dev)| dev.kept)
        .unwrap();
    let old_sb = *Filesystem::mount(base).unwrap().superblock();
    let blind = |at: u64| {
        let dev = Loose::new((img.clone(), Vec::new()), u32::MAX);
        dev.unreadable.set(Some(at));
        FsWriter::mount(dev, WriteOptions::default()).unwrap()
    };
    let w = blind(old.0);
    assert_eq!(w.old_keys(), Some(Old::Erased));
    assert!(!w.read_only());
    assert_eq!(copies(&w.into_device().seen, &old.1), [0; 0]);
    for at in [old_sb.object_table.block, old_sb.location()] {
        let w = blind(at);
        let found = w.old_keys();
        assert!(!w.read_only(), "bloc {at}");
        let left = w.into_device().seen;
        if at == old_sb.object_table.block {
            assert_eq!(found, Some(Old::Left), "bloc {at}");
            let w = FsWriter::mount(left, WriteOptions::default()).unwrap();
            assert_eq!(w.old_keys(), Some(Old::Erased));
            assert_eq!(copies(&w.into_device(), &old.1), [0; 0]);
        } else {
            // L'autre copie de ce superbloc suffit à trouver la table,
            // mais la place illisible pourrait en désigner une autre.
            assert_eq!(found, Some(Old::Left), "bloc {at}");
            assert_eq!(copies(&left, &old.1), [0; 0]);
        }
    }
}

/// La génération neuve validée, mais relue autre qu'écrite : rien n'est
/// effacé sur la foi d'un superbloc que le disque ne rend pas.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn nothing_is_erased_when_the_new_superblock_does_not_read_back() {
    for reread in [Reread::Refused, Reread::Forged] {
        let mut t = trapped();
        t.reread.set(reread);
        assert_eq!(t.w.change_passphrase(PHRASE, OTHER), Ok(Old::Left));
        assert!(t.w.read_only());
        let dev = t.w.into_device().inner;
        assert_eq!(copies(&dev, &t.old_table).len(), 1, "{reread:?}");
        assert_eq!(next_boot(&dev), (false, true));
    }
}

/// Un superbloc d'avant falsifié, qui désigne comme table des clés un bloc
/// que la génération montée tient, illisible de surcroît : la reprise ne
/// touche jamais un bloc tenu.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_forged_older_superblock_never_gets_a_live_block_erased() {
    /// Un bloc libre du volume d'essai.
    const SPARE: u64 = 1500;
    let (w, big) = volume();
    let mut dev = w.into_device();
    let NodeContent::Extents(extents) = node(&dev, big).content else {
        panic!("fichier attendu en étendues");
    };
    let live = extents[0].physical;
    let blocks = dev.block_count();
    let mut sb = [0, 1]
        .into_iter()
        .filter_map(|at| Superblock::decode(dev.block(at).unwrap(), at, blocks).ok())
        .min_by_key(|sb| sb.generation)
        .unwrap();
    assert_eq!(sb.object_table.level, 0);
    // La table des objets d'avant, recopiée ; son entrée des clés désigne
    // le bloc vivant.
    let mut table = *dev.block(sb.object_table.block).unwrap();
    let mut entries: Vec<_> = (0..RADIX_FANOUT)
        .map(|i| radix_entry(&table, i).unwrap())
        .collect();
    entries[OBJ_KEYS as usize].as_mut().unwrap().block = live;
    table = encode_radix(
        &entries,
        BlockKind::ObjectTable,
        0,
        0,
        sb.object_table.birth,
    )
    .unwrap();
    *dev.block_mut(SPARE).unwrap() = table;
    sb.object_table.block = SPARE;
    sb.object_table.checksum = crc32c(&table);
    *dev.block_mut(sb.location()).unwrap() = sb.encode().unwrap();
    let dev = Loose::new((dev, Vec::new()), u32::MAX);
    dev.unreadable.set(Some(live));
    let w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    assert_eq!(w.old_keys(), None);
    assert_eq!(w.into_device().ops.get(), 0, "rien n'a été écrit");
}

/// Une opération de clés sur le disque `dev`.
fn operate(dev: Loose, rotation: bool) -> (Answer, Loose) {
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(source(23).0).unwrap();
    let r = if rotation {
        w.rotate(PHRASE, OTHER).map(|(key, left)| (Some(key), left))
    } else {
        w.change_passphrase(PHRASE, OTHER).map(|left| (None, left))
    };
    (r, w.into_device())
}

/// Le rang de la première opération qui écrit un superbloc.
fn first_superblock(base: &MemDevice, rotation: bool) -> u32 {
    let dev = operate(Loose::new((base.clone(), Vec::new()), u32::MAX), rotation).1;
    let states = dev.states.borrow();
    let places = positions(base.block_count());
    let step = states
        .iter()
        .position(|(_, cache)| cache.iter().any(|(at, _)| places.contains(at)))
        .unwrap();
    // L'état 0 est celui d'avant toute opération.
    u32::try_from(step).unwrap() - 1
}

/// Troisième relecture, P1 : le dernier vidage refusé, chacun des deux
/// superblocs neufs gardé ou perdu par le disque. « Non faite » n'est dit
/// que si l'ancien secret ouvre au démarrage suivant ; et quand c'est le
/// nouveau qui ouvre, une rotation a rendu la clé de secours neuve.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_last_flush_that_loses_either_superblock_is_answered_truly() {
    let base = volume().0.into_device();
    for rotation in [false, true] {
        // Primaire, miroir, vidage.
        let flush = first_superblock(&base, rotation) + 2;
        for len in [1, u32::MAX] {
            for mask in 0..4 {
                let what =
                    format!("rotation {rotation}, refus ×{len}, superblocs gardés {mask:02b}");
                let mut dev = Loose::new((base.clone(), Vec::new()), flush);
                dev.len = len;
                dev.survive = Some(mask);
                let (r, dev) = operate(dev, rotation);
                let new = next_boot(&dev.seen).1;
                match r {
                    Err(Error::Io) => assert_eq!(next_boot(&dev.seen), (true, false), "{what}"),
                    Err(Error::Unsettled) => assert!(!rotation, "{what} : clé de secours perdue"),
                    Err(e) => panic!("{what} : {e:?}"),
                    Ok((key, left)) => {
                        assert_ne!((key, left), (None, Old::Unsettled), "{what}");
                        if let Some(key) = key.filter(|_| new) {
                            Filesystem::mount(dev.seen)
                                .unwrap()
                                .unlock(Secret::Recovery(&key))
                                .unwrap_or_else(|e| panic!("{what} : clé rendue : {e:?}"));
                        }
                    }
                }
            }
        }
    }
}

/// Les blocs qui portent une table des clés, quelle qu'elle soit.
fn key_nodes(dev: &MemDevice) -> Vec<u64> {
    (0..dev.block_count())
        .filter(|&at| ObjectNode::decode(dev.block(at).unwrap()).is_ok_and(|n| n.id == OBJ_KEYS))
        .collect()
}

/// Troisième relecture, p2 : une opération de clés qui échoue avant
/// d'écrire un superbloc ne laisse pas sur le disque la table neuve
/// qu'elle préparait, dès lors que le disque écrit encore.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_key_change_that_fails_early_leaves_no_new_table_behind() {
    let base = volume().0.into_device();
    let table = key_nodes(&base);
    assert_eq!(table.len(), 1);
    for rotation in [false, true] {
        for from in 0..first_superblock(&base, rotation) {
            let mut dev = Loose::new((base.clone(), Vec::new()), from);
            dev.len = 1;
            let (r, dev) = operate(dev, rotation);
            assert_eq!(r.map(drop), Err(Error::Io), "refus {from}");
            assert_eq!(key_nodes(&dev.seen), table, "refus {from}");
            assert_eq!(next_boot(&dev.seen), (true, false), "refus {from}");
        }
    }
}

/// Troisième relecture, p1 : la reprise récrit d'abord l'**autre** copie
/// du superbloc monté, jamais celle dont elle dépend.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_resumption_never_rewrites_first_the_superblock_it_was_mounted_from() {
    let base = volume().0.into_device();
    let img = (0..)
        .map(|from| change_on(&base, from))
        .find(|(r, _)| *r == Ok(Old::Left))
        .map(|(_, dev)| dev.kept)
        .unwrap();
    let sb = *Filesystem::mount(img.clone()).unwrap().superblock();
    let mirror = Superblock { mirror: true, ..sb };
    assert!(!sb.mirror);
    for (lost, first) in [
        (None, mirror.location()),
        (Some(sb.location()), sb.location()),
    ] {
        let mut img = img.clone();
        if let Some(at) = lost {
            *img.block_mut(at).unwrap() = [0; BLOCK_SIZE];
        }
        let dev = Loose::new((img, Vec::new()), u32::MAX);
        let w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
        assert_eq!(w.old_keys(), Some(Old::Erased));
        let states = w.into_device().states;
        assert_eq!(states.borrow()[1].1[0].0, first, "copie perdue : {lost:?}");
    }
}

/// Troisième relecture, p3 : la table des clés montée ne se décode plus.
/// La reprise ne peut rien juger : elle le dit au lieu de se taire.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_damaged_key_table_is_said_at_mount() {
    let mut img = volume().0.into_device();
    let at = key_nodes(&img)[0];
    img.block_mut(at).unwrap()[100] ^= 1;
    let w = FsWriter::mount(img, WriteOptions::default()).unwrap();
    assert_eq!(w.old_keys(), Some(Old::Left));
    assert!(!w.read_only());
}
