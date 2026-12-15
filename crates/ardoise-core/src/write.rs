//! Écriture en ligne par copie sur écriture.
//!
//! [`FsWriter`] tient la dernière génération validée (un [`Filesystem`]) et,
//! en mémoire, les objets modifiés depuis : rien n'atteint le disque avant
//! [`FsWriter::sync`], qui écrit une génération entière ou rien (section 6
//! de la conception). Chaque opération est atomique : elle réussit en
//! entier ou ne laisse aucun effet, y compris sur les comptes des domaines.
//!
//! Les comptes sont exacts dès l'opération : la forme des arbres est
//! canonique (module `tree`), si bien que le nombre de blocs d'un objet est
//! connu avant que ses blocs aient une adresse (allocation retardée).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use ardoise_format::{
    BLOCK_SIZE, BLOCK_SIZE_U64, BlockKind, DOMAIN_SIZE, DirEntry, DirNode, Domain, DomainKind,
    Extent, FormatError, MAX_DIR_ENTRIES, MAX_DOMAINS, MAX_EXTENT_BLOCKS, MAX_FILE_BLOCKS,
    MAX_INLINE, NODE_SPACE, NodeContent, OBJ_DOMAINS, OBJ_ROOT, OBJECT_ID_LIMIT, ObjectKind,
    ObjectNode, Pointer, blocks_for, check_domain, dir_leaf_entry_size, validate_domains,
    validate_name,
};

use crate::floor::{Shape, dir_allowance, floor, growth};
use crate::fs::{check_bounds, copy_range, corrupt, public_id};
use crate::tree::{dir_inner_nodes, extent_tree_nodes};
use crate::{BlockDevice, BlockDeviceMut, Budget, Error, Filesystem, MAX_LIST, MAX_PATH_LEN, Stat};

/// Opérations d'un lot [`FsWriter::apply`], au plus.
pub const MAX_BATCH_OPS: usize = 64;
/// Dossiers distincts nommés par un lot, au plus.
pub const MAX_BATCH_DIRS: usize = 4;

/// Une étendue neuve couvre au plus un granule de 16 blocs logiques.
const GRANULE: u64 = MAX_EXTENT_BLOCKS as u64;
/// Mémoire comptée pour un objet en attente, hors contenu.
const OBJECT_MEMORY: u64 = 512;

/// Réglages du montage en écriture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteOptions {
    /// Écrire sur un périphérique qui ne promet pas la durabilité
    /// (décision explicite de l'administrateur, conception Q10).
    pub allow_volatile: bool,
    /// Mémoire des modifications en attente, au plus (octets) ; au-delà,
    /// [`Error::PendingLimit`] : valider puis reprendre.
    pub max_pending: u64,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            allow_volatile: false,
            max_pending: 64 << 20,
        }
    }
}

/// Ce qu'une validation a écrit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncReport {
    /// Génération montée après la validation.
    pub generation: u64,
    /// Blocs écrits (superblocs compris) ; 0 s'il n'y avait rien à valider.
    pub blocks_written: u64,
}

/// Opération d'un lot atomique.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op<'a> {
    /// Renomme ou déplace une entrée ; `replace` permet d'écraser la cible.
    Rename {
        /// Dossier de départ.
        from_dir: u64,
        /// Nom de départ.
        from_name: &'a [u8],
        /// Dossier d'arrivée.
        to_dir: u64,
        /// Nom d'arrivée.
        to_name: &'a [u8],
        /// Remplacer une cible existante de même genre.
        replace: bool,
    },
    /// Supprime un fichier ou un dossier vide.
    Remove {
        /// Dossier.
        dir: u64,
        /// Nom.
        name: &'a [u8],
    },
    /// Crée un dossier (création exclusive).
    CreateDir {
        /// Dossier parent.
        dir: u64,
        /// Nom.
        name: &'a [u8],
    },
    /// Fixe la taille d'un fichier.
    Truncate {
        /// Fichier.
        id: u64,
        /// Taille en octets.
        size: u64,
    },
}

/// Étendue d'un fichier en attente : validée (sur le disque) ou neuve (en
/// mémoire, sans adresse).
#[derive(Clone, Debug)]
pub(crate) enum Ext {
    Old(Extent),
    New(u32, Rc<Vec<u8>>),
}

impl Ext {
    fn logical(&self) -> u64 {
        match self {
            Self::Old(e) => u64::from(e.logical),
            Self::New(l, _) => u64::from(*l),
        }
    }

    fn blocks(&self) -> u64 {
        match self {
            Self::Old(e) => u64::from(e.length),
            Self::New(_, d) => (d.len() / BLOCK_SIZE) as u64,
        }
    }

    fn end(&self) -> u64 {
        self.logical().saturating_add(self.blocks())
    }
}

/// Contenu d'un fichier en attente : étendues triées ; `data` blocs en
/// tout, dont `fresh` neufs.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileBody {
    pub(crate) exts: Vec<Ext>,
    data: u64,
    fresh: u64,
}

/// Feuille d'un dossier en attente.
#[derive(Clone, Debug)]
pub(crate) enum LeafState {
    Clean(Pointer),
    Dirty(Rc<Vec<DirEntry>>),
}

/// Feuille et sa première clé.
#[derive(Clone, Debug)]
pub(crate) struct Leaf {
    pub(crate) key: Vec<u8>,
    pub(crate) state: LeafState,
}

/// Contenu en attente d'un objet : inchangé, fichier, ou feuilles de dossier
/// (les niveaux internes sont reconstruits à la validation).
#[derive(Clone, Debug)]
pub(crate) enum Body {
    Clean,
    File(FileBody),
    Dir(Vec<Leaf>),
}

/// Objet modifié depuis la dernière validation.
#[derive(Clone, Debug)]
pub(crate) struct Obj {
    /// Nœud courant ; son contenu reste celui de la génération validée.
    pub(crate) node: ObjectNode,
    /// Nœud validé (`None` : objet créé depuis).
    pub(crate) old: Option<Pointer>,
    pub(crate) removed: bool,
    pub(crate) body: Body,
    /// Blocs validés que la prochaine génération ne désigne plus.
    pub(crate) dead: Vec<(u64, u64)>,
}

/// Ce qu'une opération doit laisser libre (5.11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    /// Rien : libération dont la validation tient dans le plancher.
    Nothing,
    /// Le plancher des libérations.
    Floor,
    /// La réserve entière, et au moins le plancher.
    Reserve,
}

/// Ce que fait une opération à l'objet qu'elle modifie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// Retire une entrée ou vide un fichier.
    Release,
    /// Raccourcit un fichier sans le vider.
    Shrink,
    /// Tout le reste.
    Grow,
}

/// Ce qu'une opération de classe `class` laisse libre. Une libération ne
/// garde rien si sa validation tient dans le plancher : l'objet ne grossit
/// pas (`grows` : retirer une entrée peut allonger une clé et coûter un
/// nœud interne au dossier) et son dossier reste dans ce que le plancher
/// prévoit (`over`). La table des domaines (`system`) s'écrit à la
/// validation : sa place est déjà gardée. Hors du domaine système (`user`),
/// ce qui ne libère ni ne raccourcit laisse toute la réserve.
const fn keep_for(class: Class, system: bool, user: bool, grows: bool, over: bool) -> Keep {
    match class {
        _ if system => Keep::Nothing,
        Class::Release if !grows && !over => Keep::Nothing,
        Class::Grow if user => Keep::Reserve,
        _ => Keep::Floor,
    }
}

/// Comptes d'un objet en attente : blocs comptés (5.9), blocs à écrire à la
/// validation, mémoire tenue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) blocks: u64,
    gross: u64,
    mem: u64,
    /// Nœuds internes d'un dossier chargé.
    inner: u64,
}

fn leaf_size(entries: &[DirEntry]) -> usize {
    entries.iter().fold(0, |n, e| {
        n.saturating_add(dir_leaf_entry_size(e.name.len()))
    })
}

pub(crate) fn measure(o: &Obj) -> Counts {
    if o.removed {
        return Counts {
            mem: OBJECT_MEMORY,
            ..Counts::default()
        };
    }
    match &o.body {
        Body::Clean => Counts {
            blocks: o.node.blocks,
            gross: 1,
            mem: OBJECT_MEMORY,
            inner: 0,
        },
        Body::File(f) => {
            let mem = OBJECT_MEMORY
                .saturating_add(f.fresh.saturating_mul(BLOCK_SIZE_U64))
                .saturating_add((f.exts.len() as u64).saturating_mul(48));
            if o.node.size <= MAX_INLINE as u64 {
                return Counts {
                    blocks: 1,
                    gross: 1,
                    mem,
                    inner: 0,
                };
            }
            let tree = extent_tree_nodes(f.exts.len()).saturating_add(1);
            // Au pire, la validation ne trouve que des blocs épars : chaque
            // bloc neuf devient une étendue, et l'arbre grandit d'autant.
            let fresh = usize::try_from(f.fresh).unwrap_or(usize::MAX);
            let split = extent_tree_nodes(f.exts.len().saturating_add(fresh)).saturating_add(1);
            Counts {
                blocks: tree.saturating_add(f.data),
                gross: split.saturating_add(f.fresh),
                mem,
                inner: 0,
            }
        }
        Body::Dir(leaves) => {
            let mut c = Counts {
                blocks: 1,
                gross: 1,
                mem: OBJECT_MEMORY,
                inner: 0,
            };
            for l in leaves {
                c.blocks = c.blocks.saturating_add(1);
                c.mem = c.mem.saturating_add(l.key.len() as u64).saturating_add(64);
                if let LeafState::Dirty(e) = &l.state {
                    c.gross = c.gross.saturating_add(1);
                    c.mem = c.mem.saturating_add(leaf_size(e) as u64);
                }
            }
            let inner = dir_inner_nodes(leaves.iter().map(|l| l.key.len()).collect());
            c.blocks = c.blocks.saturating_add(inner);
            c.gross = c.gross.saturating_add(inner);
            c.inner = inner;
            c
        }
    }
}

/// Lance `f` avec au plus `limit` blocs lus : ce que `f` charge en mémoire
/// est borné par ce qu'elle lit.
fn bounded<T>(
    budget: &mut Budget,
    limit: u64,
    f: impl FnOnce(&mut Budget) -> Result<T, Error>,
) -> Result<T, Error> {
    let cap = budget.remaining().min(limit);
    let mut sub = Budget::new(cap);
    let r = f(&mut sub);
    budget.take(sub.used())?;
    match r {
        Err(Error::WorkLimit) if cap == limit => Err(Error::PendingLimit),
        r => r,
    }
}

/// Entrées d'une feuille validée du dossier `id`.
fn decode_leaf<D: BlockDevice>(
    fs: &Filesystem<D>,
    id: u64,
    ptr: &Pointer,
    budget: &mut Budget,
) -> Result<Vec<DirEntry>, Error> {
    let b = fs.read_meta(ptr, BlockKind::DirTree, 0, id, budget)?;
    let bad = corrupt(ptr.block, id);
    let (h, dn) = DirNode::decode(&b).map_err(&bad)?;
    h.check(ptr, id).map_err(&bad)?;
    match dn {
        DirNode::Leaf(list) => Ok(list),
        DirNode::Inner(_) => Err(bad(FormatError::BadLevel)),
    }
}

/// Entrées de la feuille `i`, bornes vérifiées contre ses voisines.
fn read_leaf<D: BlockDevice>(
    fs: &Filesystem<D>,
    id: u64,
    leaves: &[Leaf],
    i: usize,
    budget: &mut Budget,
) -> Result<Rc<Vec<DirEntry>>, Error> {
    let leaf = leaves.get(i).ok_or(Error::NotFound)?;
    match &leaf.state {
        LeafState::Dirty(e) => Ok(e.clone()),
        LeafState::Clean(ptr) => {
            let list = decode_leaf(fs, id, ptr, budget)?;
            let keys: Vec<&[u8]> = list.iter().map(|e| e.name.as_slice()).collect();
            let upper = leaves.get(i.saturating_add(1)).map(|l| l.key.as_slice());
            check_bounds(&keys, leaf.key.as_slice(), upper, true)
                .map_err(corrupt(ptr.block, id))?;
            Ok(Rc::new(list))
        }
    }
}

/// Feuilles d'un arbre de dossier validé, dans l'ordre, sans les lire ; les
/// nœuds internes, tous reconstruits à la validation, vont dans `dead`.
#[allow(clippy::too_many_arguments)]
fn walk_dir<D: BlockDevice>(
    fs: &Filesystem<D>,
    id: u64,
    ptr: &Pointer,
    lower: &[u8],
    upper: Option<&[u8]>,
    exact: bool,
    out: (&mut Vec<Leaf>, &mut Vec<(u64, u64)>),
    budget: &mut Budget,
) -> Result<(), Error> {
    let b = fs.read_meta(ptr, BlockKind::DirTree, ptr.level, id, budget)?;
    let bad = corrupt(ptr.block, id);
    let (h, dn) = DirNode::decode(&b).map_err(&bad)?;
    h.check(ptr, id).map_err(&bad)?;
    let DirNode::Inner(list) = dn else {
        return Err(bad(FormatError::BadLevel));
    };
    let keys: Vec<&[u8]> = list.iter().map(|(k, _)| k.as_slice()).collect();
    check_bounds(&keys, lower, upper, exact).map_err(&bad)?;
    out.1.push((ptr.block, 1));
    for (i, (k, child)) in list.iter().enumerate() {
        // Le niveau décroît strictement : au plus 7 appels emboîtés.
        if child.level.checked_add(1) != Some(ptr.level) {
            return Err(bad(FormatError::BadLevel));
        }
        if child.level == 0 {
            // Chaque feuille porte au moins une entrée.
            if out.0.len() as u64 >= MAX_DIR_ENTRIES {
                return Err(bad(FormatError::BadEntryCount));
            }
            out.0.push(Leaf {
                key: k.clone(),
                state: LeafState::Clean(*child),
            });
        } else {
            let up = keys.get(i.saturating_add(1)).copied().or(upper);
            walk_dir(
                fs,
                id,
                child,
                k,
                up,
                true,
                (&mut *out.0, &mut *out.1),
                budget,
            )?;
        }
    }
    Ok(())
}

/// Charge le contenu validé d'un objet sous sa forme modifiable.
pub(crate) fn load_body<D: BlockDevice>(
    fs: &Filesystem<D>,
    node: &ObjectNode,
    dead: &mut Vec<(u64, u64)>,
    budget: &mut Budget,
) -> Result<Body, Error> {
    match &node.content {
        NodeContent::Inline(data) => {
            let mut f = FileBody::default();
            if !data.is_empty() {
                let mut block = data.clone();
                block.resize(BLOCK_SIZE, 0);
                f.exts.push(Ext::New(0, Rc::new(block)));
                f.data = 1;
                f.fresh = 1;
            }
            Ok(Body::File(f))
        }
        NodeContent::Extents(_) | NodeContent::ExtentTree(_) => {
            let list = fs.extents_of(node, budget)?;
            if let NodeContent::ExtentTree(root) = &node.content {
                fs.extent_tree_blocks(root, node.id, dead, budget)?;
            }
            let data = list.iter().map(|e| u64::from(e.length)).sum();
            Ok(Body::File(FileBody {
                exts: list.into_iter().map(Ext::Old).collect(),
                data,
                fresh: 0,
            }))
        }
        NodeContent::Directory(None) => Ok(Body::Dir(Vec::new())),
        NodeContent::Directory(Some(root)) => {
            let mut leaves = Vec::new();
            if root.level == 0 {
                let list = decode_leaf(fs, node.id, root, budget)?;
                let key = list
                    .first()
                    .map(|e| e.name.clone())
                    .ok_or_else(|| corrupt(root.block, node.id)(FormatError::BadEntryCount))?;
                leaves.push(Leaf {
                    key,
                    state: LeafState::Clean(*root),
                });
            } else {
                let out = (&mut leaves, &mut *dead);
                walk_dir(fs, node.id, root, &[], None, false, out, budget)?;
            }
            Ok(Body::Dir(leaves))
        }
    }
}

/// Lit `out.len()` octets à `offset` dans des étendues en attente ; ce
/// qu'aucune ne couvre est un trou et se lit en zéros.
pub(crate) fn read_exts<D: BlockDevice>(
    fs: &Filesystem<D>,
    id: u64,
    exts: &[Ext],
    offset: u64,
    out: &mut [u8],
    budget: &mut Budget,
) -> Result<(), Error> {
    out.fill(0);
    let end = offset.saturating_add(out.len() as u64);
    let first = exts.partition_point(|e| e.end().saturating_mul(BLOCK_SIZE_U64) <= offset);
    for e in exts.iter().skip(first) {
        let start = e.logical().saturating_mul(BLOCK_SIZE_U64);
        if start >= end {
            break;
        }
        let read;
        let data: &[u8] = match e {
            Ext::Old(x) => {
                read = fs.read_extent(x, id, budget)?;
                &read
            }
            Ext::New(_, d) => d,
        };
        let to = start.saturating_add(data.len() as u64).min(end);
        copy_range(data, start, start.max(offset), to, out, offset);
    }
    Ok(())
}

/// Pose (`new`) ou retire l'entrée `name` du dossier en attente `o` ; rend
/// l'entrée précédente. Une feuille qui déborde est coupée en deux ; après
/// un retrait, une feuille à moitié vide rejoint une voisine si les deux
/// tiennent dans un bloc ; une feuille vide disparaît.
fn edit_dir<D: BlockDevice>(
    fs: &Filesystem<D>,
    o: &mut Obj,
    name: &[u8],
    new: Option<(u64, ObjectKind)>,
    budget: &mut Budget,
) -> Result<Option<(u64, ObjectKind)>, Error> {
    let id = o.node.id;
    let Obj {
        node, body, dead, ..
    } = o;
    let Body::Dir(leaves) = body else {
        return Err(Error::NotADirectory);
    };
    let mut i = leaves
        .partition_point(|l| l.key.as_slice() <= name)
        .saturating_sub(1);
    let mut entries: Vec<DirEntry> = if leaves.is_empty() {
        Vec::new()
    } else {
        read_leaf(fs, id, leaves, i, budget)?.to_vec()
    };
    let pos = entries.binary_search_by(|e| e.name.as_slice().cmp(name));
    let prev = pos
        .ok()
        .and_then(|p| entries.get(p))
        .map(|e| (e.object, e.kind));
    match (pos, new) {
        (Ok(p), Some((object, kind))) => {
            if let Some(e) = entries.get_mut(p) {
                e.object = object;
                e.kind = kind;
            }
        }
        (Ok(p), None) => {
            entries.remove(p);
            node.size = node.size.saturating_sub(1);
        }
        (Err(p), Some((object, kind))) => {
            if node.size >= MAX_DIR_ENTRIES {
                return Err(Error::TooLarge);
            }
            node.size = node.size.saturating_add(1);
            let name = name.to_vec();
            entries.insert(p, DirEntry { name, object, kind });
        }
        (Err(_), None) => return Ok(None),
    }
    let mut retire = |leaf: Option<&Leaf>| {
        if let Some(Leaf {
            state: LeafState::Clean(p),
            ..
        }) = leaf
        {
            dead.push((p.block, 1));
        }
    };
    retire(leaves.get(i));
    if new.is_none() && !entries.is_empty() && leaf_size(&entries) < NODE_SPACE / 2 {
        // Le voisin de droite, puis celui de gauche.
        for (j, right) in [(i.saturating_add(1), true), (i.wrapping_sub(1), false)] {
            if j >= leaves.len() {
                continue;
            }
            let other = read_leaf(fs, id, leaves, j, budget)?;
            if leaf_size(&entries).saturating_add(leaf_size(&other)) > NODE_SPACE {
                continue;
            }
            retire(leaves.get(j));
            leaves.remove(j);
            if right {
                entries.extend(other.iter().cloned());
            } else {
                entries.splice(0..0, other.iter().cloned());
                i = j;
            }
            break;
        }
    }
    let mut parts = Vec::new();
    if leaf_size(&entries) > NODE_SPACE {
        // Coupe au premier nom qui fait passer la moitié : chaque moitié
        // tient dans un bloc.
        let half = leaf_size(&entries) / 2;
        let mut acc = 0usize;
        let at = entries.iter().position(|e| {
            acc = acc.saturating_add(dir_leaf_entry_size(e.name.len()));
            acc > half
        });
        let tail = entries.split_off(at.unwrap_or(1).max(1));
        parts.push(entries);
        parts.push(tail);
    } else if !entries.is_empty() {
        parts.push(entries);
    }
    let fresh = parts.into_iter().filter_map(|p| {
        Some(Leaf {
            key: p.first()?.name.clone(),
            state: LeafState::Dirty(Rc::new(p)),
        })
    });
    if leaves.is_empty() {
        leaves.extend(fresh);
    } else {
        leaves.splice(i..=i, fresh);
    }
    Ok(prev)
}

/// Fixe la taille du fichier en attente `o` à `size` et, si `patch` est
/// donné, y écrit ces octets à cette position. Les étendues des granules
/// touchés sont relues, complétées et remplacées par des étendues neuves.
fn edit_file<D: BlockDevice>(
    fs: &Filesystem<D>,
    o: &mut Obj,
    size: u64,
    patch: Option<(u64, &[u8])>,
    granule: u64,
    budget: &mut Budget,
) -> Result<(), Error> {
    let id = o.node.id;
    let old_size = o.node.size;
    let Obj {
        node, body, dead, ..
    } = o;
    let Body::File(f) = body else {
        return Err(Error::NotAFile);
    };
    let nb = blocks_for(size);
    if nb > MAX_FILE_BLOCKS {
        return Err(Error::TooLarge);
    }
    // Ce qui dépasse la nouvelle taille disparaît.
    let cut = f.exts.partition_point(|e| e.logical() < nb);
    let mut gone: Vec<Ext> = f.exts.drain(cut..).collect();
    // Plage de blocs à réécrire : celle du morceau écrit, ou le dernier
    // bloc gardé quand la coupe le traverse.
    let range = match patch {
        Some((offset, data)) => Some((
            offset / BLOCK_SIZE_U64,
            blocks_for(offset.saturating_add(data.len() as u64)),
        )),
        None => {
            let last = f.exts.last().map_or(0, Ext::end);
            let partial = size < old_size && !size.is_multiple_of(BLOCK_SIZE_U64) && last >= nb;
            (last > nb || partial).then(|| (nb.saturating_sub(1), nb))
        }
    };
    if let Some((a, b)) = range {
        // La plage, étendue à ce que ses granules portent déjà : au plus
        // une étendue par granule, sans rien allouer au-delà du besoin.
        let from = a.saturating_sub(a.checked_rem(granule).unwrap_or(0));
        let to = b.div_ceil(granule).saturating_mul(granule);
        let i = f.exts.partition_point(|e| e.end() <= from);
        let j = f.exts.partition_point(|e| e.logical() < to).max(i);
        let (mut lo, mut hi) = (a, b);
        if let (true, Some(x), Some(y)) = (i < j, f.exts.get(i), f.exts.get(j.wrapping_sub(1))) {
            lo = lo.min(x.logical());
            hi = hi.max(y.end()).min(nb);
        }
        let base = lo.saturating_mul(BLOCK_SIZE_U64);
        let len = usize::try_from(hi.saturating_sub(lo).saturating_mul(BLOCK_SIZE_U64))
            .map_err(|_| Error::TooLarge)?;
        let mut buf = vec![0u8; len];
        read_exts(
            fs,
            id,
            f.exts.get(i..j).unwrap_or(&[]),
            base,
            &mut buf,
            budget,
        )?;
        if let Some((offset, data)) = patch {
            let at = usize::try_from(offset.saturating_sub(base)).map_err(|_| Error::TooLarge)?;
            let dst = at
                .checked_add(data.len())
                .and_then(|end| buf.get_mut(at..end))
                .ok_or(Error::TooLarge)?;
            dst.copy_from_slice(data);
        }
        // Rien de l'ancien contenu ne survit au-delà de la taille : un
        // agrandissement ultérieur doit y lire des zéros.
        let keep = usize::try_from(size.saturating_sub(base)).unwrap_or(usize::MAX);
        if let Some(tail) = buf.get_mut(keep..) {
            tail.fill(0);
        }
        let mut fresh = Vec::new();
        let mut s = lo;
        while s < hi {
            let e = s
                .checked_div(granule)
                .unwrap_or(s)
                .saturating_add(1)
                .saturating_mul(granule)
                .min(hi);
            let from = usize::try_from(s.saturating_sub(lo).saturating_mul(BLOCK_SIZE_U64));
            let to = usize::try_from(e.saturating_sub(lo).saturating_mul(BLOCK_SIZE_U64));
            let (Ok(from), Ok(to), Ok(logical)) = (from, to, u32::try_from(s)) else {
                return Err(Error::TooLarge);
            };
            let piece = buf.get(from..to).ok_or(Error::TooLarge)?.to_vec();
            fresh.push(Ext::New(logical, Rc::new(piece)));
            s = e;
        }
        f.data = f.data.saturating_add(hi.saturating_sub(lo));
        f.fresh = f.fresh.saturating_add(hi.saturating_sub(lo));
        gone.extend(f.exts.splice(i..j, fresh));
    }
    for e in &gone {
        f.data = f.data.saturating_sub(e.blocks());
        match e {
            Ext::Old(x) => dead.push((x.physical, u64::from(x.length))),
            Ext::New(..) => f.fresh = f.fresh.saturating_sub(e.blocks()),
        }
    }
    node.size = size;
    Ok(())
}

/// Journal d'annulation d'une opération.
#[derive(Debug, Default)]
struct Undo {
    objects: Vec<(u64, Option<Obj>)>,
    usage: Vec<(usize, u64)>,
}

/// Volume Ardoise monté en écriture.
#[derive(Debug)]
pub struct FsWriter<D> {
    pub(crate) fs: Filesystem<D>,
    opts: WriteOptions,
    pub(crate) read_only: bool,
    pub(crate) dirty: BTreeMap<u64, Obj>,
    pub(crate) domains: Vec<Domain>,
    pub(crate) dirty_domains: BTreeSet<usize>,
    pub(crate) next_object: u64,
    pub(crate) clock: u64,
    pub(crate) cursor: u64,
    /// Blocs que la validation en attente écrira pour les objets.
    pub(crate) gross: u64,
    pub(crate) mem: u64,
    /// Nombre de domaines de la génération validée.
    pub(crate) committed_domains: usize,
    undo: Option<Undo>,
}

fn load_domains<D: BlockDevice>(fs: &Filesystem<D>) -> Result<Vec<Domain>, Error> {
    let budget = &mut Budget::new(8192);
    let node = fs.node_any(OBJ_DOMAINS, budget)?;
    let bad = corrupt(0, OBJ_DOMAINS);
    // Borne vérifiée avant d'allouer : 32 768 domaines de 128 octets.
    let size = usize::try_from(node.size)
        .ok()
        .filter(|s| *s as u64 <= MAX_DOMAINS.saturating_mul(DOMAIN_SIZE as u64))
        .ok_or_else(|| bad(FormatError::BadSize))?;
    let mut buf = vec![0u8; size];
    fs.read_content(&node, 0, &mut buf, budget)?;
    let list = buf
        .chunks_exact(DOMAIN_SIZE)
        .filter_map(|c| c.first_chunk::<DOMAIN_SIZE>())
        .map(Domain::decode)
        .collect::<Result<Vec<_>, _>>()
        .map_err(&bad)?;
    validate_domains(&list).map_err(&bad)?;
    Ok(list)
}

impl<D: BlockDeviceMut> FsWriter<D> {
    /// Monte le volume en écriture. Il reste en lecture seule
    /// ([`FsWriter::read_only`]) si le périphérique ne promet pas la
    /// durabilité sans `allow_volatile`, ou si le volume porte une fonction
    /// inconnue compatible en lecture seule.
    ///
    /// # Errors
    /// Celles de [`Filesystem::mount`] ; table des domaines illisible.
    pub fn mount(dev: D, opts: WriteOptions) -> Result<Self, Error> {
        let volatile = !dev.durable() && !opts.allow_volatile;
        let fs = Filesystem::mount(dev)?;
        let domains = load_domains(&fs)?;
        Ok(Self {
            read_only: volatile || fs.sb.read_only_features(),
            next_object: fs.sb.next_object,
            clock: fs.sb.commit_time,
            cursor: 2,
            fs,
            opts,
            dirty: BTreeMap::new(),
            committed_domains: domains.len(),
            domains,
            dirty_domains: BTreeSet::new(),
            gross: 0,
            mem: 0,
            undo: None,
        })
    }

    /// Dernière génération validée, telle que montée.
    pub const fn committed(&self) -> &Filesystem<D> {
        &self.fs
    }

    /// Rend le périphérique ; les modifications en attente sont perdues.
    pub fn into_device(self) -> D {
        self.fs.into_device()
    }

    /// Le volume refuse-t-il toute écriture ?
    pub const fn read_only(&self) -> bool {
        self.read_only
    }

    /// Mémoire tenue par les modifications en attente (octets), bornée par
    /// [`WriteOptions::max_pending`] : contenus écrits, feuilles de dossier
    /// modifiées, 512 octets par objet touché, supprimé ou non.
    pub const fn pending_memory(&self) -> u64 {
        self.mem
    }

    /// Y a-t-il des modifications en attente de validation ?
    pub fn pending(&self) -> bool {
        !self.dirty.is_empty() || !self.dirty_domains.is_empty()
    }

    /// Heure courante (ns UTC) donnée aux modifications qui suivent.
    pub const fn set_clock(&mut self, now: u64) {
        self.clock = now;
    }

    /// Domaines de quota, usage en attente compris.
    pub fn domains(&self) -> &[Domain] {
        &self.domains
    }

    /// Abandonne les modifications en attente : retour à la dernière
    /// génération validée.
    ///
    /// # Errors
    /// Table des domaines illisible.
    pub fn discard(&mut self) -> Result<(), Error> {
        self.domains = load_domains(&self.fs)?;
        self.committed_domains = self.domains.len();
        self.dirty.clear();
        self.dirty_domains.clear();
        self.next_object = self.fs.sb.next_object;
        self.gross = 0;
        self.mem = 0;
        Ok(())
    }

    fn log(&mut self, id: u64) {
        if let Some(u) = &mut self.undo
            && !u.objects.iter().any(|(i, _)| *i == id)
        {
            u.objects.push((id, self.dirty.get(&id).cloned()));
        }
    }

    /// Exécute `f` en entier ou pas du tout : sur une erreur, objets,
    /// usages et compteurs reprennent leur valeur d'avant.
    fn atomically<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let saved = (self.next_object, self.gross, self.mem);
        let touched = self.dirty_domains.clone();
        self.undo = Some(Undo::default());
        let r = f(self);
        let undo = self.undo.take().unwrap_or_default();
        if r.is_err() {
            for (id, o) in undo.objects.into_iter().rev() {
                match o {
                    Some(o) => self.dirty.insert(id, o),
                    None => self.dirty.remove(&id),
                };
            }
            for (d, usage) in undo.usage.into_iter().rev() {
                if let Some(dom) = self.domains.get_mut(d) {
                    dom.usage = usage;
                }
            }
            (self.next_object, self.gross, self.mem) = saved;
            self.dirty_domains = touched;
        }
        r
    }

    /// Objet modifiable : chargé de la génération validée à son premier
    /// usage, sauvegardé dans le journal de l'opération.
    fn obj_mut(&mut self, id: u64, budget: &mut Budget) -> Result<&mut Obj, Error> {
        self.log(id);
        if !self.dirty.contains_key(&id) {
            let ptr = self.fs.node_pointer_any(id, budget)?;
            let node = self.fs.node_at(&ptr, id, budget)?;
            let system = id == OBJ_DOMAINS;
            self.total(
                Counts::default(),
                measure_clean(&node),
                Keep::Nothing,
                system,
            )?;
            self.dirty.insert(
                id,
                Obj {
                    node,
                    old: Some(ptr),
                    removed: false,
                    body: Body::Clean,
                    dead: Vec::new(),
                },
            );
        }
        self.dirty
            .get_mut(&id)
            .filter(|o| !o.removed)
            .ok_or(Error::NotFound)
    }

    /// Passe l'usage du domaine `domain` de `from` à `to` blocs comptés.
    fn usage(&mut self, domain: u32, from: u64, to: u64) -> Result<(), Error> {
        let d = usize::try_from(domain).map_err(|_| Error::UnknownDomain)?;
        let dom = self.domains.get_mut(d).ok_or(Error::UnknownDomain)?;
        let usage = dom.usage.saturating_sub(from).saturating_add(to);
        // Refusé : un usage qui monte au-delà de la limite. Un usage qui
        // baisse ou ne bouge pas ne l'est jamais.
        if usage > dom.limit.max(dom.usage) {
            return Err(Error::QuotaExceeded);
        }
        if let Some(u) = &mut self.undo {
            u.usage.push((d, dom.usage));
        }
        dom.usage = usage;
        self.dirty_domains.insert(d);
        Ok(())
    }

    /// Blocs libres fermés à ce qui ne libère rien (conception, 5.11) : le
    /// plancher des libérations et ce que la validation en attente ajoute
    /// de métadonnées. Tant qu'une génération validée a laissé ce plancher
    /// libre, les suivantes le laissent aussi, et la suppression d'un
    /// fichier ou d'un dossier vide, ou la troncature d'un fichier à
    /// zéro, validée seule, ne répond jamais [`Error::NoSpace`].
    pub fn floor_blocks(&self) -> u64 {
        let sb = &self.fs.sb;
        let shape = |objects, domains: usize| Shape {
            total: sb.total_blocks,
            reserved: sb.reserved_blocks,
            map_level: sb.space_map.level,
            objects,
            domains: domains as u64,
        };
        let after = shape(self.next_object, self.domains.len());
        floor(&after).saturating_add(growth(
            &shape(sb.next_object, self.committed_domains),
            &after,
        ))
    }

    /// Met à jour les totaux de la validation en attente. Tout bloc neuf
    /// s'écrit dans l'espace libre de la génération validée, ce qu'elle
    /// libère n'étant réemployable qu'après elle ; `keep` dit ce qu'il doit
    /// en rester (5.11). Une libération n'est jamais refusée ici faute de
    /// place : seule sa validation sait si elle tient.
    fn total(
        &mut self,
        before: Counts,
        after: Counts,
        keep: Keep,
        system: bool,
    ) -> Result<(), Error> {
        let gross = self
            .gross
            .saturating_sub(before.gross)
            .saturating_add(after.gross);
        let mem = self
            .mem
            .saturating_sub(before.mem)
            .saturating_add(after.mem);
        let sb = &self.fs.sb;
        let kept = match keep {
            Keep::Nothing => None,
            Keep::Floor => Some(self.floor_blocks()),
            Keep::Reserve => Some(self.floor_blocks().max(sb.reserved_blocks)),
        };
        if let Some(kept) = kept
            && after.gross > before.gross
            && sb.used_blocks.saturating_add(gross) > sb.total_blocks.saturating_sub(kept)
        {
            return Err(Error::NoSpace);
        }
        // Refusée : une mémoire qui monte au-delà de la borne. Ce qui la
        // baisse ou la laisse où elle est passe toujours.
        if !system && mem > self.opts.max_pending.max(self.mem) {
            return Err(Error::PendingLimit);
        }
        self.gross = gross;
        self.mem = mem;
        Ok(())
    }

    /// Comptes de l'objet `id` passés de `before` à leur valeur courante :
    /// quota du domaine, place ([`keep_for`]), mémoire.
    fn admit(&mut self, id: u64, before: Counts, class: Class) -> Result<(), Error> {
        let (domain, after) = self
            .dirty
            .get(&id)
            .map_or((0, Counts::default()), |o| (o.node.domain, measure(o)));
        self.usage(domain, before.blocks, after.blocks)?;
        let grows = after.blocks > before.blocks;
        let over = after.inner > dir_allowance(self.fs.sb.reserved_blocks);
        // Un dossier ne grandit pas au-delà de ce que le plancher garde
        // pour ses suppressions.
        if class == Class::Grow && over && grows {
            return Err(Error::NoSpace);
        }
        let system = id == OBJ_DOMAINS;
        let keep = keep_for(class, system, domain != 0, grows, over);
        self.total(before, after, keep, system)
    }

    /// Applique `f` au contenu modifiable de l'objet `id`, chargé au
    /// besoin, puis règle ses comptes.
    fn edit<T>(
        &mut self,
        id: u64,
        class: Class,
        budget: &mut Budget,
        f: impl FnOnce(&Filesystem<D>, &mut Obj, &mut Budget) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let clock = self.clock;
        let limit = (self.opts.max_pending / BLOCK_SIZE_U64).max(64);
        let before = measure(self.obj_mut(id, budget)?);
        let mut o = self.dirty.remove(&id).ok_or(Error::NotFound)?;
        let r = (|| {
            if matches!(o.body, Body::Clean) {
                o.body = bounded(budget, limit, |b| {
                    load_body(&self.fs, &o.node, &mut o.dead, b)
                })?;
            }
            f(&self.fs, &mut o, budget)
        })();
        // Modification = max(horloge, précédente + 1 ns).
        o.node.modified = clock.max(o.node.modified.saturating_add(1));
        self.dirty.insert(id, o);
        let out = r?;
        self.admit(id, before, class)?;
        Ok(out)
    }

    fn dir_set(
        &mut self,
        dir: u64,
        name: &[u8],
        new: Option<(u64, ObjectKind)>,
        budget: &mut Budget,
    ) -> Result<Option<(u64, ObjectKind)>, Error> {
        let class = if new.is_none() {
            Class::Release
        } else {
            Class::Grow
        };
        self.edit(dir, class, budget, |fs, o, b| edit_dir(fs, o, name, new, b))
    }

    fn file_set(
        &mut self,
        id: u64,
        size: Option<u64>,
        patch: Option<(u64, &[u8])>,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let node = &self.obj_mut(id, budget)?.node;
        if node.kind == ObjectKind::Directory {
            return Err(Error::NotAFile);
        }
        let old = node.size;
        let end = patch.map_or(Some(0), |(offset, data)| {
            offset.checked_add(data.len() as u64)
        });
        let size = size.unwrap_or(old).max(end.ok_or(Error::TooLarge)?);
        let class = match patch {
            None if size == 0 => Class::Release,
            None if size <= old => Class::Shrink,
            _ => Class::Grow,
        };
        // La table des domaines s'écrit bloc par bloc : aucune de ses
        // étendues ne peut être coupée par la fragmentation, sa forme est
        // connue avant la validation.
        let granule = if id == OBJ_DOMAINS { 1 } else { GRANULE };
        self.edit(id, class, budget, |fs, o, b| {
            edit_file(fs, o, size, patch, granule, b)
        })
    }

    /// Retire l'objet `id` de la prochaine génération.
    fn drop_object(&mut self, id: u64, budget: &mut Budget) -> Result<(), Error> {
        let o = self.obj_mut(id, budget)?;
        if o.node.kind == ObjectKind::Directory && o.node.size != 0 {
            return Err(Error::NotEmpty);
        }
        let before = measure(o);
        let domain = o.node.domain;
        o.removed = true;
        let file = o.node.kind != ObjectKind::Directory;
        let after = match o.old {
            // Né depuis la dernière validation : il n'en reste rien.
            None => {
                self.dirty.remove(&id);
                Counts::default()
            }
            // Fichier validé : la validation relira son contenu pour le
            // libérer. Rien de ce qui attendait pour lui ne reste en
            // mémoire, et son nœud redevient celui du disque.
            Some(ptr) if file => {
                let node = self.fs.node_at(&ptr, id, budget)?;
                // Ce que la validation relira se lit d'abord ici, sous le
                // budget de l'appelant : un arbre abîmé refuse la
                // suppression au lieu de faire tomber la validation, et
                // avec elle ce qu'attendaient les autres.
                let limit = (self.opts.max_pending / BLOCK_SIZE_U64).max(64);
                bounded(budget, limit, |b| {
                    load_body(&self.fs, &node, &mut Vec::new(), b)
                })?;
                let o = self.dirty.get_mut(&id).ok_or(Error::NotFound)?;
                o.node = node;
                o.body = Body::Clean;
                o.dead = Vec::new();
                measure(o)
            }
            // Dossier validé, vide : ses feuilles retirées attendent déjà
            // dans `dead`, rien d'autre n'est à relire.
            Some(_) => self.dirty.get(&id).map(measure).unwrap_or_default(),
        };
        self.usage(domain, before.blocks, 0)?;
        self.total(before, after, Keep::Nothing, true)
    }

    fn expect_dir(&self, id: u64, budget: &mut Budget) -> Result<Stat, Error> {
        let st = self.stat(id, budget)?;
        if st.kind == ObjectKind::Directory {
            Ok(st)
        } else {
            Err(Error::NotADirectory)
        }
    }

    fn create_raw(
        &mut self,
        parent: u64,
        name: &[u8],
        kind: ObjectKind,
        budget: &mut Budget,
    ) -> Result<u64, Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        let dir = self.expect_dir(parent, budget)?;
        match self.lookup(parent, name, budget) {
            Ok(_) => return Err(Error::Exists),
            Err(Error::NotFound) => {}
            Err(e) => return Err(e),
        }
        let id = self.next_object;
        if id >= OBJECT_ID_LIMIT {
            return Err(Error::TooLarge);
        }
        // Un superbloc dont le prochain identifiant est déjà pris ment : le
        // suivre écraserait un objet vivant sans rien dire.
        match self.fs.table_entry(id, budget) {
            Err(Error::NotFound) => {}
            Ok(taken) => return Err(corrupt(taken.block, id)(FormatError::BadObjectId)),
            Err(e) => return Err(e),
        }
        self.next_object = id.saturating_add(1);
        let (content, body) = match kind {
            ObjectKind::File => (
                NodeContent::Inline(Vec::new()),
                Body::File(FileBody::default()),
            ),
            ObjectKind::Directory => (NodeContent::Directory(None), Body::Dir(Vec::new())),
            ObjectKind::DomainTable => return Err(Error::InvalidName),
        };
        let node = ObjectNode {
            id,
            generation: 0,
            kind,
            domain: dir.domain,
            size: 0,
            created: self.clock,
            modified: self.clock,
            parent,
            blocks: 1,
            content,
        };
        self.log(id);
        self.dirty.insert(
            id,
            Obj {
                node,
                old: None,
                removed: false,
                body,
                dead: Vec::new(),
            },
        );
        self.admit(id, Counts::default(), Class::Grow)?;
        self.dir_set(parent, name, Some((id, kind)), budget)?;
        Ok(id)
    }

    fn remove_raw(&mut self, dir: u64, name: &[u8], budget: &mut Budget) -> Result<(), Error> {
        let (id, _) = self.lookup(dir, name, budget)?;
        self.drop_object(id, budget)?;
        self.dir_set(dir, name, None, budget)?;
        Ok(())
    }

    fn rename_raw(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        validate_name(to.1).map_err(|_| Error::InvalidName)?;
        let (id, kind) = self.lookup(from.0, from.1, budget)?;
        let source = self.expect_dir(from.0, budget)?;
        let target = self.expect_dir(to.0, budget)?;
        if from == to {
            return Ok(());
        }
        if kind == ObjectKind::Directory {
            if source.domain != target.domain {
                return Err(Error::CrossDomain);
            }
            // Le dossier d'arrivée n'est ni le dossier déplacé ni l'un de
            // ses descendants ; le budget borne la remontée.
            let mut cur = to.0;
            while cur != OBJ_ROOT {
                if cur == id {
                    return Err(Error::InvalidMove);
                }
                cur = self.stat(cur, budget)?.parent;
            }
        }
        match self.lookup(to.0, to.1, budget) {
            Ok((other, other_kind)) => {
                if !replace {
                    return Err(Error::Exists);
                }
                if other_kind != kind {
                    return Err(if kind == ObjectKind::Directory {
                        Error::NotADirectory
                    } else {
                        Error::NotAFile
                    });
                }
                self.drop_object(other, budget)?;
            }
            Err(Error::NotFound) => {}
            Err(e) => return Err(e),
        }
        self.dir_set(from.0, from.1, None, budget)?;
        self.dir_set(to.0, to.1, Some((id, kind)), budget)?;
        if from.0 != to.0 {
            let o = self.obj_mut(id, budget)?;
            o.node.parent = to.0;
            let (old, blocks) = (o.node.domain, measure(o).blocks);
            // Un fichier prend le domaine du dossier d'arrivée, recompté
            // d'un bloc par ses « blocs comptés », sans relire son contenu.
            if kind == ObjectKind::File && old != target.domain {
                o.node.domain = target.domain;
                self.usage(old, blocks, 0)?;
                self.usage(target.domain, 0, blocks)?;
            }
        }
        Ok(())
    }

    /// Crée un fichier ou un dossier vide `name` dans `parent` (création
    /// exclusive) ; il hérite du domaine de `parent`. Rend son identifiant.
    ///
    /// # Errors
    /// [`Error::Exists`], [`Error::QuotaExceeded`], [`Error::NoSpace`]…
    pub fn create(
        &mut self,
        parent: u64,
        name: &[u8],
        kind: ObjectKind,
        budget: &mut Budget,
    ) -> Result<u64, Error> {
        self.atomically(|w| w.create_raw(parent, name, kind, budget))
    }

    /// Écrit `data` à `offset` dans le fichier `id`, agrandi au besoin ;
    /// la plage entre l'ancienne fin et `offset` est un trou.
    ///
    /// # Errors
    /// [`Error::QuotaExceeded`] ou [`Error::NoSpace`], sans effet.
    pub fn write_at(
        &mut self,
        id: u64,
        offset: u64,
        data: &[u8],
        budget: &mut Budget,
    ) -> Result<(), Error> {
        public_id(id)?;
        if data.is_empty() {
            return match self.stat(id, budget)?.kind {
                ObjectKind::File => Ok(()),
                _ => Err(Error::NotAFile),
            };
        }
        self.atomically(|w| w.file_set(id, None, Some((offset, data)), budget))
    }

    /// Fixe la taille du fichier `id` ; un agrandissement crée un trou.
    ///
    /// # Errors
    /// [`Error::TooLarge`], [`Error::NotAFile`]…
    pub fn truncate(&mut self, id: u64, size: u64, budget: &mut Budget) -> Result<(), Error> {
        public_id(id)?;
        self.atomically(|w| w.file_set(id, Some(size), None, budget))
    }

    /// Supprime le fichier ou le dossier vide `name` de `dir`. Ne dépend
    /// d'aucun quota et peut puiser dans la réserve.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::NotEmpty`]…
    pub fn remove(&mut self, dir: u64, name: &[u8], budget: &mut Budget) -> Result<(), Error> {
        self.atomically(|w| w.remove_raw(dir, name, budget))
    }

    /// Renomme ou déplace `from` (dossier, nom) vers `to` ; avec `replace`,
    /// une cible de même genre (dossier : vide) est remplacée dans la même
    /// génération.
    ///
    /// # Errors
    /// [`Error::Exists`], [`Error::InvalidMove`], [`Error::CrossDomain`]…
    pub fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        self.atomically(|w| w.rename_raw(from, to, replace, budget))
    }

    /// Applique un lot d'au plus 64 opérations sur au plus 4 dossiers, dans
    /// l'ordre, en entier ou pas du tout ; une validation ne le coupe
    /// jamais.
    ///
    /// # Errors
    /// [`Error::BatchTooLarge`] ; l'erreur de la première opération refusée.
    pub fn apply(&mut self, ops: &[Op<'_>], budget: &mut Budget) -> Result<(), Error> {
        let mut dirs = BTreeSet::new();
        for op in ops {
            match *op {
                Op::Rename {
                    from_dir, to_dir, ..
                } => {
                    dirs.insert(from_dir);
                    dirs.insert(to_dir);
                }
                Op::Remove { dir, .. } | Op::CreateDir { dir, .. } => {
                    dirs.insert(dir);
                }
                Op::Truncate { .. } => {}
            }
        }
        if ops.len() > MAX_BATCH_OPS || dirs.len() > MAX_BATCH_DIRS {
            return Err(Error::BatchTooLarge);
        }
        self.atomically(|w| {
            for op in ops {
                match *op {
                    Op::Rename {
                        from_dir,
                        from_name,
                        to_dir,
                        to_name,
                        replace,
                    } => w.rename_raw((from_dir, from_name), (to_dir, to_name), replace, budget)?,
                    Op::Remove { dir, name } => w.remove_raw(dir, name, budget)?,
                    Op::CreateDir { dir, name } => {
                        w.create_raw(dir, name, ObjectKind::Directory, budget)?;
                    }
                    Op::Truncate { id, size } => {
                        public_id(id)?;
                        w.file_set(id, Some(size), None, budget)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Crée un domaine de quota vide ; rend son numéro.
    ///
    /// # Errors
    /// [`Error::TooLarge`] au-delà de 32 768 domaines ;
    /// [`Error::UnknownDomain`] pour un genre système ;
    /// [`Error::NoSpace`] si la table agrandie entamait le plancher des
    /// libérations.
    pub fn create_domain(
        &mut self,
        limit: u64,
        user: u64,
        application: u64,
        kind: DomainKind,
    ) -> Result<u32, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let index = self.domains.len();
        let d = Domain {
            limit,
            usage: 0,
            user,
            application,
            kind,
        };
        if index as u64 >= MAX_DOMAINS {
            return Err(Error::TooLarge);
        }
        check_domain(index, &d).map_err(|_| Error::UnknownDomain)?;
        self.domains.push(d);
        // Une table des domaines plus grande renchérit toute libération :
        // le plancher doit rester libre.
        let sb = &self.fs.sb;
        let need = sb.used_blocks.saturating_add(self.gross);
        if need.saturating_add(self.floor_blocks()) > sb.total_blocks {
            self.domains.pop();
            return Err(Error::NoSpace);
        }
        self.dirty_domains.insert(index);
        u32::try_from(index).map_err(|_| Error::TooLarge)
    }

    /// Change la limite d'un domaine (jamais celle du domaine système).
    ///
    /// # Errors
    /// [`Error::QuotaExceeded`] si l'usage la dépasse déjà.
    pub fn set_limit(&mut self, domain: u32, limit: u64) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let d = usize::try_from(domain).map_err(|_| Error::UnknownDomain)?;
        let dom = self
            .domains
            .get_mut(d)
            .filter(|_| d != 0)
            .ok_or(Error::UnknownDomain)?;
        if dom.usage > limit {
            return Err(Error::QuotaExceeded);
        }
        dom.limit = limit;
        self.dirty_domains.insert(d);
        Ok(())
    }

    /// Range un fichier ou un dossier **vide** dans le domaine `domain` :
    /// ce qui y sera créé ensuite en hérite.
    ///
    /// # Errors
    /// [`Error::NotEmpty`], [`Error::UnknownDomain`],
    /// [`Error::QuotaExceeded`].
    pub fn set_domain(&mut self, id: u64, domain: u32, budget: &mut Budget) -> Result<(), Error> {
        if id < ardoise_format::FIRST_USER_OBJECT {
            return Err(Error::NotFound);
        }
        self.atomically(|w| {
            let o = w.obj_mut(id, budget)?;
            if o.node.kind == ObjectKind::Directory && o.node.size != 0 {
                return Err(Error::NotEmpty);
            }
            let (old, blocks) = (o.node.domain, measure(o).blocks);
            o.node.domain = domain;
            w.usage(old, blocks, 0)?;
            w.usage(domain, 0, blocks)
        })
    }

    /// Écrit dans la table des domaines (objet 1) les enregistrements
    /// changés ; elle se compte elle-même dans le domaine système.
    pub(crate) fn flush_domains(&mut self) -> Result<(), Error> {
        if self.dirty_domains.is_empty() {
            return Ok(());
        }
        self.atomically(Self::write_domains)
    }

    fn write_domains(&mut self) -> Result<(), Error> {
        let budget = &mut Budget::new(u64::MAX);
        let size = (self.domains.len() as u64).saturating_mul(DOMAIN_SIZE as u64);
        // Le domaine 0 d'abord et en dernier : écrire la table change son
        // propre usage, qui ne bouge plus une fois ses granules réécrits.
        let mut todo: Vec<usize> = core::iter::once(0)
            .chain(self.dirty_domains.iter().copied())
            .collect();
        for _ in 0..4 {
            todo.push(0);
            for d in todo.drain(..) {
                let record = self.domains.get(d).ok_or(Error::UnknownDomain)?.encode();
                let at = (d as u64).saturating_mul(DOMAIN_SIZE as u64);
                self.file_set(OBJ_DOMAINS, Some(size), Some((at, &record)), budget)?;
            }
            let written = self.read_domain_zero(budget)?;
            if self.domains.first() == Some(&written) {
                return Ok(());
            }
        }
        Err(FormatError::UsageMismatch.into())
    }

    fn read_domain_zero(&self, budget: &mut Budget) -> Result<Domain, Error> {
        let mut record = [0u8; DOMAIN_SIZE];
        if let Some(Obj {
            body: Body::File(f),
            ..
        }) = self.dirty.get(&OBJ_DOMAINS)
        {
            read_exts(&self.fs, OBJ_DOMAINS, &f.exts, 0, &mut record, budget)?;
        }
        Ok(Domain::decode(&record)?)
    }
}

/// Comptes d'un objet validé tout juste chargé.
fn measure_clean(node: &ObjectNode) -> Counts {
    Counts {
        blocks: node.blocks,
        gross: 1,
        mem: OBJECT_MEMORY,
        inner: 0,
    }
}

impl<D: BlockDevice> FsWriter<D> {
    /// Métadonnées d'un objet, modifications en attente comprises.
    ///
    /// # Errors
    /// [`Error::NotFound`]…
    pub fn stat(&self, id: u64, budget: &mut Budget) -> Result<Stat, Error> {
        let Some(o) = self.dirty.get(&id) else {
            return self.fs.stat(id, budget);
        };
        public_id(id)?;
        if o.removed {
            return Err(Error::NotFound);
        }
        Ok(Stat {
            id,
            kind: o.node.kind,
            size: o.node.size,
            created: o.node.created,
            modified: o.node.modified,
            parent: o.node.parent,
            domain: o.node.domain,
            blocks: measure(o).blocks,
        })
    }

    /// Cherche `name` dans le dossier `dir`, modifications en attente
    /// comprises.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::NotADirectory`]…
    pub fn lookup(
        &self,
        dir: u64,
        name: &[u8],
        budget: &mut Budget,
    ) -> Result<(u64, ObjectKind), Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        self.list_from(dir, name, true, 1, budget)?
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| (e.object, e.kind))
            .ok_or(Error::NotFound)
    }

    /// Entrées du dossier `dir` après `after`, au plus `max` (plafonné à
    /// [`MAX_LIST`]), modifications en attente comprises.
    ///
    /// # Errors
    /// [`Error::NotADirectory`]…
    pub fn list(
        &self,
        dir: u64,
        after: Option<&[u8]>,
        max: usize,
        budget: &mut Budget,
    ) -> Result<Vec<DirEntry>, Error> {
        if let Some(a) = after {
            validate_name(a).map_err(|_| Error::InvalidName)?;
        }
        self.list_from(dir, after.unwrap_or(&[]), false, max, budget)
    }

    /// Entrées de nom > `key` (≥ si `inclusive`).
    fn list_from(
        &self,
        dir: u64,
        key: &[u8],
        inclusive: bool,
        max: usize,
        budget: &mut Budget,
    ) -> Result<Vec<DirEntry>, Error> {
        public_id(dir)?;
        let leaves = match self.dirty.get(&dir) {
            Some(o) if o.removed => return Err(Error::NotFound),
            Some(Obj {
                body: Body::Dir(leaves),
                ..
            }) => leaves,
            Some(o) if o.node.kind != ObjectKind::Directory => return Err(Error::NotADirectory),
            _ if inclusive => {
                return self.fs.lookup(dir, key, budget).map(|(object, kind)| {
                    vec![DirEntry {
                        name: key.to_vec(),
                        object,
                        kind,
                    }]
                });
            }
            _ => {
                let after = (!key.is_empty()).then_some(key);
                return self.fs.list(dir, after, max, budget);
            }
        };
        let max = max.min(MAX_LIST);
        let mut out = Vec::new();
        let first = leaves
            .partition_point(|l| l.key.as_slice() <= key)
            .saturating_sub(1);
        for i in first..leaves.len() {
            for e in read_leaf(&self.fs, dir, leaves, i, budget)?.iter() {
                if out.len() < max && (e.name.as_slice() > key || (inclusive && e.name == key)) {
                    out.push(e.clone());
                }
            }
            if out.len() >= max {
                break;
            }
        }
        Ok(out)
    }

    /// Lit jusqu'à `buf.len()` octets du fichier `id` à `offset`,
    /// modifications en attente comprises.
    ///
    /// # Errors
    /// [`Error::NotAFile`]…
    pub fn read_at(
        &self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        budget: &mut Budget,
    ) -> Result<usize, Error> {
        public_id(id)?;
        let (size, f) = match self.dirty.get(&id) {
            Some(o) if o.removed => return Err(Error::NotFound),
            Some(Obj {
                node,
                body: Body::File(f),
                ..
            }) => (node.size, f),
            Some(o) if o.node.kind != ObjectKind::File => return Err(Error::NotAFile),
            _ => return self.fs.read_at(id, offset, buf, budget),
        };
        let avail = usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX);
        let len = avail.min(buf.len());
        let out = buf.get_mut(..len).ok_or(Error::TooLarge)?;
        read_exts(&self.fs, id, &f.exts, offset, out, budget)?;
        Ok(len)
    }

    /// Résout un chemin depuis la racine, modifications en attente
    /// comprises.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::InvalidName`]…
    pub fn resolve(&self, path: &[u8], budget: &mut Budget) -> Result<(u64, ObjectKind), Error> {
        if path.len() > MAX_PATH_LEN {
            return Err(Error::InvalidName);
        }
        let mut cur = (OBJ_ROOT, ObjectKind::Directory);
        for comp in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            if cur.1 != ObjectKind::Directory {
                return Err(Error::NotADirectory);
            }
            cur = self.lookup(cur.0, comp, budget)?;
        }
        Ok(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_release_that_fits_the_floor_keeps_nothing() {
        use Class::{Grow, Release, Shrink};
        use Keep::{Floor, Nothing, Reserve};
        // (classe, système, hors domaine système, grossit, dossier trop grand)
        for (class, system, user, grows, over, keep) in [
            (Release, false, false, false, false, Nothing),
            (Release, false, true, false, false, Nothing),
            // Une libération qui coûte plus que le plancher ne prévoit.
            (Release, false, false, true, false, Floor),
            (Release, false, true, false, true, Floor),
            // Raccourcir ouvre la réserve, pas le plancher.
            (Shrink, false, false, false, false, Floor),
            (Shrink, false, true, false, false, Floor),
            (Grow, false, false, false, false, Floor),
            (Grow, false, true, false, false, Reserve),
            (Grow, false, true, true, true, Reserve),
            // La table des domaines : sa place est déjà gardée.
            (Grow, true, false, true, true, Nothing),
            (Shrink, true, true, false, false, Nothing),
        ] {
            let what = (class, system, user, grows, over);
            assert_eq!(keep_for(class, system, user, grows, over), keep, "{what:?}");
        }
    }
}
