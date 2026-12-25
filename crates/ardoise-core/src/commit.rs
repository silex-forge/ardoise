//! Validation d'une génération (section 6 de la conception) : allouer et
//! écrire les blocs neufs dans l'espace libre de la génération validée,
//! vider, écrire le superbloc et son miroir, vider. Rien de ce que la
//! génération libère n'est réemployé avant elle.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, DirNode, Extent, FormatError, HEADER_SIZE,
    INCOMPAT_DATES, NodeContent, OBJ_DOMAINS, OBJ_KEYS, Pointer, RADIX_FANOUT,
    RO_COMPAT_OBJECT_COUNTS, Superblock, bitmap_get, bitmap_set, check_radix, encode_radix,
    max_inline, max_node_extents, radix_capacity, radix_digit, radix_entry, radix_height_for,
    seal_bitmap,
};

use crate::crypt::Rng;
use crate::fs::corrupt;
use crate::tree::{dir_levels, extent_tree, extent_tree_nodes};
use crate::write::cles::{seal_inline, seal_piece};
use crate::write::{
    Body, Ext, FsWriter, LeafState, Obj, SyncReport, load_body, measure, read_exts,
};
use crate::{BlockDeviceMut, Budget, Error, Filesystem};

/// Tours du point fixe de la carte d'espace, au plus : chaque tour alloue
/// ou rend au moins un bloc de la carte, qui en compte bien moins.
const MAP_ROUNDS: usize = 4096;

/// Une « erreur qui ne doit jamais arriver » de la validation.
fn bug() -> Error {
    FormatError::NodeOverflow.into()
}

/// Feuille de la carte touchée par la validation : `bits` porte la
/// génération validée plus les allocations ; `freed`, ce qui est libéré et
/// ne sera réemployable qu'après.
struct MapLeaf {
    bits: Box<Block>,
    freed: Option<Box<Block>>,
}

/// Bloc de la carte à réécrire : entrées validées (radix), bloc neuf.
struct Planned {
    entries: Vec<Option<Pointer>>,
    new: Option<u64>,
    ptr: Option<Pointer>,
}

/// Bloc de la table des objets à réécrire : celui de la génération
/// validée (ou aucun), ou un niveau neuf au-dessus de sa racine.
enum Old {
    Disk(Option<Pointer>),
    Wrap(Pointer),
}

/// Validation en cours.
struct Commit {
    generation: u64,
    /// Étendues définitives des fichiers aux données neuves, par objet.
    lists: BTreeMap<u64, Vec<Extent>>,
    /// Données neuves à écrire : premier bloc, tampon, plage du tampon.
    writes: Vec<(u64, Rc<Vec<u8>>, usize, usize)>,
    /// Données en ligne scellées d'avance, par objet : tout l'aléa se tire
    /// avant la première écriture.
    inline: BTreeMap<u64, Vec<u8>>,
    leaves: BTreeMap<u64, MapLeaf>,
    plan: BTreeMap<(u8, u64), Planned>,
    cursor: u64,
    used: u64,
    written: u64,
    budget: Budget,
}

fn all_entries(b: &Block) -> Result<Vec<Option<Pointer>>, FormatError> {
    (0..RADIX_FANOUT).map(|i| radix_entry(b, i)).collect()
}

fn slot(digit: u64) -> usize {
    usize::try_from(digit).unwrap_or(usize::MAX)
}

/// Premier bit d'une plage de `n` bits nuls dans `[from, limit)`.
fn find_run(bits: &Block, from: u64, limit: u64, n: u64) -> Option<u64> {
    let mut run = 0u64;
    let mut b = from;
    while b < limit {
        let byte = slot(b / 8).saturating_add(HEADER_SIZE);
        if run == 0 && b.is_multiple_of(8) && bits.get(byte) == Some(&0xFF) {
            b = b.saturating_add(8);
        } else if bitmap_get(bits, b) {
            run = 0;
            b = b.saturating_add(1);
        } else {
            run = run.saturating_add(1);
            b = b.saturating_add(1);
            if run == n {
                return b.checked_sub(n);
            }
        }
    }
    None
}

impl Commit {
    /// Bits validés de la feuille `f` de la carte (zéros si absente).
    fn load_leaf<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        f: u64,
    ) -> Result<Box<Block>, Error> {
        let bits = fs.map_leaf(f, &mut self.budget)?;
        Ok(Box::new(bits.unwrap_or([0u8; BLOCK_SIZE])))
    }

    fn leaf_mut<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        f: u64,
    ) -> Result<&mut MapLeaf, Error> {
        if !self.leaves.contains_key(&f) {
            let bits = self.load_leaf(fs, f)?;
            self.leaves.insert(f, MapLeaf { bits, freed: None });
        }
        self.leaves.get_mut(&f).ok_or_else(bug)
    }

    /// Alloue `n` blocs contigus (au plus 16) libres dans la génération
    /// validée : premier ajustement depuis le curseur, dans une feuille.
    fn alloc<D: BlockDeviceMut>(&mut self, fs: &mut Filesystem<D>, n: u64) -> Result<u64, Error> {
        let total = fs.sb.total_blocks;
        if self.used.saturating_add(n) > total {
            return Err(Error::NoSpace);
        }
        let count = total.div_ceil(BITMAP_BITS);
        let start = self.cursor / BITMAP_BITS;
        // Un tour complet, la feuille de départ revue depuis son début.
        for k in 0..=count {
            let f = start.saturating_add(k).checked_rem(count).unwrap_or(0);
            let base = f.saturating_mul(BITMAP_BITS);
            let from = if k == 0 { self.cursor % BITMAP_BITS } else { 0 };
            let limit = total.saturating_sub(base).min(BITMAP_BITS);
            let found = match self.leaves.get(&f) {
                Some(l) => find_run(&l.bits, from, limit, n),
                None => {
                    let bits = self.load_leaf(fs, f)?;
                    let found = find_run(&bits, from, limit, n);
                    if found.is_some() {
                        self.leaves.insert(f, MapLeaf { bits, freed: None });
                    }
                    found
                }
            };
            if let Some(bit) = found {
                let at = base.saturating_add(bit);
                let vol = fs.volume();
                let leaf = self.leaf_mut(fs, f)?;
                for b in bit..bit.saturating_add(n) {
                    // Une carte qui laisse libre un superbloc ment.
                    if vol.is_superblock(base.saturating_add(b)) {
                        return Err(corrupt(at, 0)(FormatError::SpaceMapMismatch));
                    }
                    bitmap_set(&mut leaf.bits, b, true);
                }
                self.cursor = at.saturating_add(n);
                self.used = self.used.saturating_add(n);
                return Ok(at);
            }
        }
        Err(Error::NoSpace)
    }

    /// Libère `n` blocs de la génération validée (ou alloués plus tôt dans
    /// cette validation) ; ils restent occupés jusqu'à la suivante.
    fn free<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        start: u64,
        n: u64,
    ) -> Result<(), Error> {
        let vol = fs.volume();
        vol.check_range(start, n).map_err(corrupt(start, 0))?;
        for block in start..start.saturating_add(n) {
            let bit = block % BITMAP_BITS;
            let leaf = self.leaf_mut(fs, block / BITMAP_BITS)?;
            let freed = leaf
                .freed
                .get_or_insert_with(|| Box::new([0u8; BLOCK_SIZE]));
            // Libre ou déjà libéré : la carte ou l'arbre ment.
            if !bitmap_get(&leaf.bits, bit) || bitmap_get(freed, bit) {
                return Err(corrupt(block, 0)(FormatError::SpaceMapMismatch));
            }
            bitmap_set(freed, bit, true);
            self.used = self.used.saturating_sub(1);
        }
        Ok(())
    }

    /// Les plages que cette validation a libérées, dans l'ordre : ce que
    /// la génération d'avant tenait et que la nouvelle ne désigne plus.
    fn freed_runs(&self) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for (f, leaf) in &self.leaves {
            let Some(freed) = &leaf.freed else { continue };
            for bit in (0..BITMAP_BITS).filter(|&bit| bitmap_get(freed, bit)) {
                let block = f.saturating_mul(BITMAP_BITS).saturating_add(bit);
                match runs.last_mut() {
                    Some((start, n)) if start.saturating_add(*n) == block => {
                        *n = n.saturating_add(1);
                    }
                    _ => runs.push((block, 1)),
                }
            }
        }
        runs
    }

    fn put<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        at: u64,
        b: &Block,
    ) -> Result<(), Error> {
        self.written = self.written.saturating_add(1);
        fs.dev.write_block(at, b).map_err(|_| Error::Io)
    }

    fn flush<D: BlockDeviceMut>(&mut self, fs: &mut Filesystem<D>) -> Result<(), Error> {
        fs.dev.flush().map_err(|_| Error::Io)
    }

    /// Écrit un bloc de métadonnées neuf ; rend son pointeur.
    fn meta<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        b: &Block,
        kind: BlockKind,
        level: u8,
    ) -> Result<Pointer, Error> {
        let at = self.alloc(fs, 1)?;
        self.put(fs, at, b)?;
        Ok(Pointer {
            block: at,
            birth: self.generation,
            checksum: crc32c(b),
            kind,
            level,
        })
    }

    /// Alloue `n` blocs en aussi peu de plages contiguës que l'espace
    /// libre le permet : d'un seul tenant, sinon par moitiés.
    fn alloc_runs<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        n: u64,
    ) -> Result<Vec<(u64, u64)>, Error> {
        let mut runs = Vec::new();
        let (mut left, mut size) = (n, n);
        while left > 0 {
            size = size.min(left);
            match self.alloc(fs, size) {
                Ok(at) => {
                    runs.push((at, size));
                    left = left.saturating_sub(size);
                }
                Err(Error::NoSpace) if size > 1 => size = size.div_ceil(2),
                Err(e) => return Err(e),
            }
        }
        Ok(runs)
    }

    /// Donne une adresse aux données neuves du fichier `o` et arrête sa
    /// liste d'étendues ; rend ses blocs comptés. Une étendue neuve
    /// qu'aucune plage libre ne contient d'un seul tenant est coupée : le
    /// fichier compte alors plus d'étendues que prévu à l'opération.
    fn place<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        o: &Obj,
        rng: &mut Option<Rng>,
    ) -> Result<u64, Error> {
        let counted = measure(o).blocks;
        let Body::File(f) = &o.body else {
            return Ok(counted);
        };
        let sealed = o.node.object_nonce.is_some();
        if o.removed || o.node.size <= max_inline(sealed) as u64 {
            if sealed && !o.removed {
                let mut data = vec![0u8; usize::try_from(o.node.size).map_err(|_| bug())?];
                read_exts(fs, &o.node, &f.exts, 0, &mut data, &mut self.budget)?;
                let stored = seal_inline(fs, rng, &o.node, data)?;
                self.inline.insert(o.node.id, stored);
            }
            return Ok(counted);
        }
        let mut list = Vec::new();
        let mut data = 0u64;
        for e in &f.exts {
            match e {
                Ext::Old(x) => {
                    data = data.saturating_add(u64::from(x.length));
                    list.push(*x);
                }
                Ext::New(logical, bytes) => {
                    let mut from = 0usize;
                    for (at, n) in self.alloc_runs(fs, (bytes.len() / BLOCK_SIZE) as u64)? {
                        let len = usize::try_from(n).map_err(|_| bug())?;
                        let to = from.saturating_add(len.saturating_mul(BLOCK_SIZE));
                        let done = u32::try_from(from / BLOCK_SIZE).map_err(|_| bug())?;
                        let first = logical.saturating_add(done);
                        // Une étendue d'un fichier chiffré est scellée ici,
                        // une fois sa longueur connue (0.19.0).
                        let (out, a, b, seal) =
                            seal_piece(fs, rng, &o.node, first, bytes, from, to)?;
                        list.push(Extent {
                            logical: first,
                            length: u16::try_from(n).map_err(|_| bug())?,
                            physical: at,
                            birth: self.generation,
                            checksum: crc32c(out.get(a..b).ok_or_else(bug)?),
                            seal,
                        });
                        self.writes.push((at, out, a, b));
                        data = data.saturating_add(n);
                        from = to;
                    }
                }
            }
        }
        let blocks = extent_tree_nodes(list.len(), o.node.object_nonce.is_some())
            .saturating_add(1)
            .saturating_add(data);
        self.lists.insert(o.node.id, list);
        Ok(blocks)
    }

    /// Écrit les données neuves placées par [`Self::place`].
    fn write_data<D: BlockDeviceMut>(&mut self, fs: &mut Filesystem<D>) -> Result<(), Error> {
        for (at, bytes, from, to) in core::mem::take(&mut self.writes) {
            let part = bytes.get(from..to).ok_or_else(bug)?;
            for (i, chunk) in part.chunks_exact(BLOCK_SIZE).enumerate() {
                let b = chunk.first_chunk::<BLOCK_SIZE>().ok_or_else(bug)?;
                self.put(fs, at.saturating_add(i as u64), b)?;
            }
        }
        Ok(())
    }

    /// Écrit l'objet `o` ; rend son nouveau pointeur, `None` s'il est
    /// supprimé. Tout ce que la génération validée désignait pour lui et
    /// que la nouvelle ne désigne plus est libéré.
    fn object<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        o: &Obj,
        blocks: u64,
    ) -> Result<Option<Pointer>, Error> {
        let id = o.node.id;
        if let Some(p) = &o.old {
            self.free(fs, p.block, 1)?;
        }
        for (start, n) in &o.dead {
            self.free(fs, *start, *n)?;
        }
        let mut node = o.node.clone();
        node.generation = self.generation;
        node.blocks = blocks;
        let sealed = node.object_nonce.is_some();
        let inline = node.size <= max_inline(sealed) as u64;
        let loaded;
        let body = match &o.body {
            Body::Clean if o.removed && !matches!(o.node.content, NodeContent::Inline(_)) => {
                let mut dead = Vec::new();
                loaded = load_body(fs, &o.node, &mut dead, &mut self.budget)?;
                for (start, n) in dead {
                    self.free(fs, start, n)?;
                }
                &loaded
            }
            body => body,
        };
        match body {
            Body::Clean => {}
            Body::File(f) => {
                for e in &f.exts {
                    if let (Ext::Old(x), true) = (e, o.removed || inline) {
                        self.free(fs, x.physical, u64::from(x.length))?;
                    }
                }
                let list = self.lists.remove(&id).unwrap_or_default();
                node.content = if o.removed {
                    node.content
                } else if let Some(stored) = self.inline.remove(&id) {
                    NodeContent::Inline(stored)
                } else if inline {
                    let mut data = vec![0u8; usize::try_from(node.size).map_err(|_| bug())?];
                    read_exts(fs, &o.node, &f.exts, 0, &mut data, &mut self.budget)?;
                    NodeContent::Inline(data)
                } else if list.len() <= max_node_extents(sealed) {
                    NodeContent::Extents(list)
                } else {
                    let generation = self.generation;
                    let emit = |b: &Block, kind, level| self.meta(fs, b, kind, level);
                    NodeContent::ExtentTree(extent_tree(&list, id, generation, emit)?)
                };
            }
            Body::Dir(leaves) => {
                let mut nodes = Vec::new();
                for l in leaves {
                    let ptr = match &l.state {
                        LeafState::Clean(p) => *p,
                        LeafState::Dirty(entries) => {
                            let b =
                                DirNode::Leaf(entries.to_vec()).encode(id, self.generation, 0)?;
                            self.meta(fs, &b, BlockKind::DirTree, 0)?
                        }
                    };
                    nodes.push((l.key.clone(), ptr));
                }
                if !o.removed {
                    let generation = self.generation;
                    let root = dir_levels(nodes, Vec::len, |level, group| {
                        let b = DirNode::Inner(group).encode(id, generation, level)?;
                        self.meta(fs, &b, BlockKind::DirTree, level)
                    })?;
                    node.content = NodeContent::Directory(root);
                }
            }
        }
        if o.removed {
            return Ok(None);
        }
        let b = node.encode()?;
        Ok(Some(self.meta(fs, &b, BlockKind::ObjectNode, 0)?))
    }

    /// Réécrit le chemin de la table des objets vers chaque entrée de
    /// `ups` (triées par identifiant, toutes sous ce bloc) ; rend le
    /// nouveau bloc, `None` s'il n'a plus d'entrée.
    fn radix<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        old: Old,
        level: u8,
        pos: u64,
        ups: &[(u64, Option<Pointer>)],
    ) -> Result<Option<Pointer>, Error> {
        let mut entries = vec![None; slot(RADIX_FANOUT)];
        let unit = radix_capacity(level);
        let mut rest = ups;
        match old {
            Old::Disk(p) if ups.is_empty() => return Ok(p),
            Old::Disk(None) => {}
            Old::Disk(Some(p)) => {
                let b = fs.read_meta(&p, BlockKind::ObjectTable, level, 0, &mut self.budget)?;
                check_radix(&b, &p, pos).map_err(corrupt(p.block, 0))?;
                self.free(fs, p.block, 1)?;
                entries = all_entries(&b).map_err(corrupt(p.block, 0))?;
            }
            Old::Wrap(root) => {
                // Niveau ajouté au-dessus de la racine validée, qui en
                // devient le premier descendant.
                let below = level.saturating_sub(1);
                let (group, tail) = rest.split_at(rest.partition_point(|(i, _)| *i < unit));
                rest = tail;
                let child = if below == root.level {
                    Old::Disk(Some(root))
                } else {
                    Old::Wrap(root)
                };
                let first = self.radix(fs, child, below, pos, group)?;
                if let Some(entry) = entries.first_mut() {
                    *entry = first;
                }
            }
        }
        while let Some((id, _)) = rest.first() {
            let digit = radix_digit(*id, level);
            let base = pos.saturating_add(digit.saturating_mul(unit));
            let n = rest.partition_point(|(i, _)| *i < base.saturating_add(unit));
            let (group, tail) = rest.split_at(n.max(1));
            rest = tail;
            let entry = entries.get_mut(slot(digit)).ok_or_else(bug)?;
            *entry = match level.checked_sub(1) {
                None => group.last().and_then(|(_, p)| *p),
                Some(below) => self.radix(fs, Old::Disk(*entry), below, base, group)?,
            };
        }
        if entries.iter().all(Option::is_none) {
            return Ok(None);
        }
        let b = encode_radix(
            &entries,
            BlockKind::ObjectTable,
            level,
            pos,
            self.generation,
        )?;
        Ok(Some(self.meta(fs, &b, BlockKind::ObjectTable, level)?))
    }

    /// Nouvelle racine de la table des objets, rehaussée si `next` (le
    /// prochain identifiant) dépasse sa capacité.
    fn table<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        ups: &[(u64, Option<Pointer>)],
        next: u64,
    ) -> Result<Pointer, Error> {
        let root = fs.sb.object_table;
        let top = root.level.max(radix_height_for(next).saturating_sub(1));
        let old = if top == root.level {
            Old::Disk(Some(root))
        } else {
            Old::Wrap(root)
        };
        self.radix(fs, old, top, 0, ups)?.ok_or_else(bug)
    }

    /// Inscrit au plan le chemin de la carte vers la feuille `f` ; les
    /// blocs validés de ce chemin seront libérés (`dead`).
    fn plan_path<D: BlockDeviceMut>(
        &mut self,
        fs: &mut Filesystem<D>,
        f: u64,
        dead: &mut Vec<u64>,
    ) -> Result<(), Error> {
        let root = fs.sb.space_map;
        let mut ptr = Some(root);
        for depth in (1..=root.level.saturating_add(1)).rev() {
            let level = depth.saturating_sub(1);
            let index = f.checked_div(radix_capacity(depth)).unwrap_or(0);
            if !self.plan.contains_key(&(depth, index)) {
                let entries = match ptr {
                    Some(p) => {
                        let b =
                            fs.read_meta(&p, BlockKind::SpaceMap, level, 0, &mut self.budget)?;
                        let pos = index.saturating_mul(radix_capacity(depth));
                        check_radix(&b, &p, pos).map_err(corrupt(p.block, 0))?;
                        dead.push(p.block);
                        all_entries(&b).map_err(corrupt(p.block, 0))?
                    }
                    None => vec![None; slot(RADIX_FANOUT)],
                };
                self.plan.insert(
                    (depth, index),
                    Planned {
                        entries,
                        new: None,
                        ptr: None,
                    },
                );
            }
            ptr = self
                .plan
                .get(&(depth, index))
                .and_then(|p| p.entries.get(slot(radix_digit(f, level))).copied())
                .flatten();
        }
        dead.extend(ptr.map(|p| p.block));
        self.plan.insert(
            (0, f),
            Planned {
                entries: Vec::new(),
                new: None,
                ptr: None,
            },
        );
        Ok(())
    }

    /// Bits de la feuille `f` dans la nouvelle génération.
    fn sealed_bits(&self, f: u64) -> Block {
        let mut b = [0u8; BLOCK_SIZE];
        if let Some(l) = self.leaves.get(&f) {
            b = *l.bits;
            if let Some(freed) = &l.freed {
                for (x, y) in b.iter_mut().zip(freed.iter()).skip(HEADER_SIZE) {
                    *x &= !*y;
                }
            }
        }
        b
    }

    /// Le bloc `(depth, index)` de la carte existe-t-il dans la nouvelle
    /// génération ? Une feuille, si elle a un bit ; un bloc de radix, si
    /// l'un de ses enfants existe.
    fn exists(&self, depth: u8, index: u64) -> bool {
        let Some(below) = depth.checked_sub(1) else {
            return self
                .sealed_bits(index)
                .iter()
                .skip(HEADER_SIZE)
                .any(|b| *b != 0);
        };
        let Some(p) = self.plan.get(&(depth, index)) else {
            return false;
        };
        p.entries.iter().enumerate().any(|(c, old)| {
            let child = index.saturating_mul(RADIX_FANOUT).saturating_add(c as u64);
            match self.plan.get(&(below, child)) {
                Some(p) => p.new.is_some(),
                None => old.is_some(),
            }
        })
    }

    /// Écrit la carte d'espace de la nouvelle génération ; rend sa racine.
    /// La carte se décrit elle-même : allouer ou libérer un de ses blocs
    /// touche une feuille, donc un chemin de plus à réécrire ; on répète
    /// jusqu'à ce que plus rien ne bouge.
    fn space_map<D: BlockDeviceMut>(&mut self, fs: &mut Filesystem<D>) -> Result<Pointer, Error> {
        let mut settled = false;
        for _ in 0..MAP_ROUNDS {
            let mut changed = false;
            let mut dead = Vec::new();
            let touched: Vec<u64> = self.leaves.keys().copied().collect();
            for f in touched {
                if !self.plan.contains_key(&(0, f)) {
                    self.plan_path(fs, f, &mut dead)?;
                    changed = true;
                }
            }
            for block in dead {
                self.free(fs, block, 1)?;
            }
            let keys: Vec<(u8, u64)> = self.plan.keys().copied().collect();
            for (depth, index) in keys {
                let exists = self.exists(depth, index);
                let new = self.plan.get(&(depth, index)).and_then(|p| p.new);
                let update = match (exists, new) {
                    (true, None) => Some(self.alloc(fs, 1)?),
                    (false, Some(block)) => {
                        // Jamais écrit ni désigné : rendu tout de suite.
                        let leaf = self.leaf_mut(fs, block / BITMAP_BITS)?;
                        bitmap_set(&mut leaf.bits, block % BITMAP_BITS, false);
                        self.used = self.used.saturating_sub(1);
                        None
                    }
                    _ => continue,
                };
                if let Some(p) = self.plan.get_mut(&(depth, index)) {
                    p.new = update;
                }
                changed = true;
            }
            if !changed {
                settled = true;
                break;
            }
        }
        if !settled {
            return Err(bug());
        }
        if self.plan.is_empty() {
            // Rien d'alloué ni de libéré : la carte validée vaut encore.
            return Ok(fs.sb.space_map);
        }
        let keys: Vec<(u8, u64)> = self.plan.keys().copied().collect();
        // Du bas vers la racine : les clés sont triées par profondeur.
        for (depth, index) in keys {
            let Some(at) = self.plan.get(&(depth, index)).and_then(|p| p.new) else {
                continue;
            };
            let (block, kind) = match depth.checked_sub(1) {
                None => {
                    let mut b = self.sealed_bits(index);
                    seal_bitmap(&mut b, index, self.generation)?;
                    (b, BlockKind::Bitmap)
                }
                Some(level) => {
                    let old = self.plan.get(&(depth, index)).ok_or_else(bug)?;
                    let entries: Vec<Option<Pointer>> = old
                        .entries
                        .iter()
                        .enumerate()
                        .map(|(c, old)| {
                            let child = index.saturating_mul(RADIX_FANOUT).saturating_add(c as u64);
                            self.plan.get(&(level, child)).map_or(*old, |p| p.ptr)
                        })
                        .collect();
                    let pos = index.saturating_mul(radix_capacity(depth));
                    let b =
                        encode_radix(&entries, BlockKind::SpaceMap, level, pos, self.generation)?;
                    (b, BlockKind::SpaceMap)
                }
            };
            self.put(fs, at, &block)?;
            let ptr = Pointer {
                block: at,
                birth: self.generation,
                checksum: crc32c(&block),
                kind,
                level: depth.saturating_sub(1),
            };
            if let Some(p) = self.plan.get_mut(&(depth, index)) {
                p.ptr = Some(ptr);
            }
        }
        let top = fs.sb.space_map.level.saturating_add(1);
        self.plan.get(&(top, 0)).and_then(|p| p.ptr).ok_or_else(bug)
    }
}

impl<D: BlockDeviceMut> FsWriter<D> {
    /// Valide les modifications en attente : une génération entière, ou
    /// rien. Sans modification en attente, ne fait rien.
    ///
    /// Au premier échec d'écriture ou de vidage, ou devant une structure
    /// abîmée, le volume passe en **lecture seule** et la génération
    /// précédente reste la dernière (les modifications en attente sont
    /// abandonnées). [`Error::NoSpace`], et [`Error::QuotaExceeded`] quand
    /// la fragmentation coûte à un fichier un nœud d'arbre que son domaine
    /// n'a plus, laissent le volume en écriture et les modifications en
    /// attente : en supprimer ou les abandonner ([`FsWriter::discard`]).
    ///
    /// # Errors
    /// [`Error::ReadOnly`], [`Error::Io`], [`Error::NoSpace`],
    /// [`Error::QuotaExceeded`], [`Error::Corrupted`].
    pub fn sync(&mut self) -> Result<SyncReport, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if !self.pending() {
            return Ok(SyncReport {
                generation: self.fs.sb.generation,
                blocks_written: 0,
            });
        }
        let r = self.commit();
        match r {
            // Sans aléa, rien n'est écrit (tout se scelle avant) : le
            // volume reste en écriture, les modifications en attente.
            Ok(_) | Err(Error::NoSpace | Error::QuotaExceeded | Error::NoEntropy) => {}
            Err(_) => {
                self.read_only = true;
                // Sans effet si la table des domaines est illisible :
                // plus rien ne s'écrira de toute façon.
                let _ = self.discard();
            }
        }
        r
    }

    /// Valide ; sur échec, retire des domaines ce que la fragmentation
    /// leur avait ajouté : une nouvelle tentative le recomptera.
    ///
    /// Sans modification en attente, une génération de plus qui désigne
    /// tout ce que désignait la précédente : seuls les superblocs
    /// s'écrivent (`supersede`, dans `write/cles.rs`).
    pub(crate) fn commit(&mut self) -> Result<SyncReport, Error> {
        let mut late = Vec::new();
        // Le générateur sort du moteur le temps de la validation, et y
        // revient quoi qu'il arrive.
        let mut rng = self.rng.take();
        let r = self.commit_with(&mut late, &mut rng);
        self.rng = rng;
        if r.is_err() {
            for (domain, n) in late {
                if let Some(d) = self.domains.get_mut(domain) {
                    d.usage = d.usage.saturating_sub(n);
                }
            }
        }
        r
    }

    fn commit_with(
        &mut self,
        added: &mut Vec<(usize, u64)>,
        rng: &mut Option<Rng>,
    ) -> Result<SyncReport, Error> {
        let sb = self.fs.sb;
        // La génération 2⁶⁴ − 1 est la dernière (5.4).
        let generation = sb.generation.checked_add(1).ok_or(Error::ReadOnly)?;
        let mut c = Commit {
            generation,
            lists: BTreeMap::new(),
            writes: Vec::new(),
            inline: BTreeMap::new(),
            leaves: BTreeMap::new(),
            plan: BTreeMap::new(),
            cursor: self.cursor,
            used: sb.used_blocks,
            written: 0,
            budget: Budget::new(u64::MAX),
        };
        // Dernier point avant l'écriture (relecture de la 0.21.7, m5) :
        // rien ne se valide dont le chiffrement contredit le domaine — un
        // fichier sans nonce d'un domaine qui chiffre partirait en clair.
        // Aucun chemin n'y mène aujourd'hui (`edit` le refuse avant).
        for o in self.dirty.values().filter(|o| !o.removed) {
            self.cipher_agrees(&o.node)?;
        }
        // Adresses des données neuves, donc blocs comptés définitifs : un
        // fichier coupé par la fragmentation compte ses nœuds d'arbre en
        // plus, portés à l'usage de son domaine, dans sa limite.
        let mut blocks = BTreeMap::new();
        for (id, o) in self.dirty.iter().filter(|(id, _)| **id != OBJ_DOMAINS) {
            let counted = c.place(&mut self.fs, o, rng)?;
            let late = counted.saturating_sub(measure(o).blocks);
            let domain = usize::try_from(o.node.domain).map_err(|_| bug())?;
            if let (true, Some(d)) = (late > 0, self.domains.get_mut(domain)) {
                if d.limit.saturating_sub(d.usage) < late {
                    return Err(Error::QuotaExceeded);
                }
                d.usage = d.usage.saturating_add(late);
                added.push((domain, late));
                self.dirty_domains.insert(domain);
            }
            blocks.insert(*id, counted);
        }
        self.flush_domains()?;
        if let Some(table) = self.dirty.get(&OBJ_DOMAINS) {
            // La table se compte elle-même : coupée au point de changer de
            // forme, son propre usage serait faux.
            let counted = c.place(&mut self.fs, table, rng)?;
            if counted != measure(table).blocks {
                return Err(Error::NoSpace);
            }
            blocks.insert(OBJ_DOMAINS, counted);
        }
        c.write_data(&mut self.fs)?;
        let mut ups = Vec::new();
        for (id, o) in &self.dirty {
            let counted = blocks.get(id).copied().unwrap_or(0);
            let ptr = c.object(&mut self.fs, o, counted)?;
            if let (OBJ_KEYS, Some(posed)) = (*id, self.posed.as_mut()) {
                posed.table = ptr.map(|p| p.block);
            }
            ups.push((*id, ptr));
        }
        let object_table = c.table(&mut self.fs, &ups, self.next_object)?;
        let space_map = c.space_map(&mut self.fs)?;
        let new = Superblock {
            mirror: false,
            // Une fonction compatible inconnue est effacée (5.4).
            compat: 0,
            // Les domaines comptent leurs objets (0.18.0) : dit dès la
            // première validation, un volume d'avant compris.
            ro_compat: sb.ro_compat | RO_COMPAT_OBJECT_COUNTS,
            // Le chiffrement, posé par `activate` (0.19.0) ; les dates
            // (0.20.0), dès la première validation : tout nœud écrit
            // depuis peut être daté.
            incompat: sb.incompat | self.incompat | INCOMPAT_DATES,
            generation,
            object_table,
            space_map,
            next_object: self.next_object,
            commit_time: self.clock.max(sb.commit_time),
            used_blocks: c.used,
            ..sb
        };
        let mirror = Superblock {
            mirror: true,
            ..new
        };
        let (primary, copy) = (new.encode()?, mirror.encode()?);
        c.flush(&mut self.fs)?;
        // Avant les superblocs : si le périphérique refuse le miroir ou
        // le dernier vidage, le primaire peut être posé, et une opération
        // de clés doit encore savoir quoi effacer, et à quoi comparer ce
        // qu'elle relit (relectures de la 0.22.0, M1 et n6).
        if let Some(posed) = self.posed.as_mut() {
            posed.runs = c.freed_runs();
            posed.sb = Some(new);
        }
        c.put(&mut self.fs, new.location(), &primary)?;
        c.put(&mut self.fs, mirror.location(), &copy)?;
        c.flush(&mut self.fs)?;
        self.cursor = c.cursor;
        self.fs.sb = new;
        self.dirty.clear();
        self.dirty_domains.clear();
        self.committed_domains = self.domains.len();
        self.gross = 0;
        self.mem = 0;
        Ok(SyncReport {
            generation,
            blocks_written: c.written,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Carte dont les bits `ones` sont à 1.
    fn bits(ones: &[u64]) -> Block {
        let mut b = [0u8; BLOCK_SIZE];
        for bit in ones {
            bitmap_set(&mut b, *bit, true);
        }
        b
    }

    #[test]
    fn find_run_returns_the_first_fit_from_its_start() {
        let all: Vec<u64> = (0..64).collect();
        // Plage libre dès le départ, sans regarder plus loin.
        let mut b = bits(&[]);
        for bit in 512..520 {
            bitmap_set(&mut b, bit, true);
        }
        assert_eq!(find_run(&b, 8, 100, 4), Some(8));
        assert_eq!(find_run(&b, 9, 100, 4), Some(9));
        // Octets pleins sautés, plage à cheval sur deux octets.
        let mut full = bits(&all);
        bitmap_set(&mut full, 30, false);
        bitmap_set(&mut full, 31, false);
        bitmap_set(&mut full, 32, false);
        assert_eq!(find_run(&full, 0, 64, 3), Some(30));
        assert_eq!(find_run(&full, 0, 64, 4), None);
        assert_eq!(find_run(&full, 31, 64, 2), Some(31));
        assert_eq!(find_run(&full, 32, 64, 2), None);
        // La limite borne la plage ; un bit occupé la recommence.
        assert_eq!(find_run(&bits(&[2]), 0, 5, 2), Some(0));
        assert_eq!(find_run(&bits(&[1]), 0, 4, 2), Some(2));
        assert_eq!(find_run(&bits(&[1]), 0, 3, 2), None);
        assert_eq!(find_run(&bits(&[]), 0, 16, 16), Some(0));
        assert_eq!(find_run(&bits(&[]), 1, 16, 16), None);
    }
}
