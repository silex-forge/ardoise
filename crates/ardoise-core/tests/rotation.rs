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

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Error, Filesystem, FsWriter, IoError, MemDevice, Old, Secret,
    WriteOptions,
};
use ardoise_format::{BLOCK_SIZE, Block, NodeContent, OBJ_KEYS, positions};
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
                    Err(Error::Unsettled) => "incertaine",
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
        self.inner.read_block(index, buf)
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
    old_table: Vec<u8>,
}

fn trapped() -> Trap {
    let (w, _) = volume();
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
    };
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(source(23).0).unwrap();
    w.unlock(Secret::Passphrase(PHRASE)).unwrap();
    Trap {
        w,
        superblocks,
        flushes,
        once,
        old_table,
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
/// confirme qu'il tiendra : ni réussite, ni clé de secours — incertain.
/// Le moteur, lui, sert ce qu'un montage servirait : la phrase neuve.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn a_rotation_whose_mirror_is_refused_for_good_is_unsettled_and_gives_no_key() {
    let mut t = trapped();
    t.superblocks.set(Some(1));
    assert_eq!(t.w.rotate(PHRASE, OTHER).map(drop), Err(Error::Unsettled));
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
    assert_eq!(t.w.rotate(PHRASE, OTHER).map(drop), Err(Error::Unsettled));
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
