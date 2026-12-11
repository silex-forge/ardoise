//! Construction hors ligne d'une image à partir d'une arborescence en
//! mémoire (`ardoise mkfs`). Elle écrit la génération 1 d'un volume neuf,
//! bloc après bloc, sans passer par le chemin d'écriture en ligne (A.2).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, BLOCK_SIZE_U64, Block, BlockKind, DirEntry, DirNode, Domain,
    DomainKind, EXTENT_INNER_MAX, EXTENT_LEAF_MAX, Extent, ExtentNode, FIRST_USER_OBJECT,
    FormatError, MAX_DIR_ENTRIES, MAX_EXTENT_BLOCKS, MAX_FILE_BLOCKS, MAX_INLINE, MAX_NODE_EXTENTS,
    MAX_VOLUME_BLOCKS, MIN_VOLUME_BLOCKS, NODE_SPACE, NodeContent, OBJ_DOMAINS, OBJ_ROOT,
    OBJECT_ID_LIMIT, ObjectKind, ObjectNode, Pointer, RADIX_FANOUT, Superblock, bitmap_set,
    bitmap_set_range, blocks_for, dir_inner_entry_size, dir_leaf_entry_size, encode_radix,
    radix_capacity, radix_height_for, seal_bitmap, validate_name,
};

/// Entrées d'un bloc de radix, pour les tableaux de la construction.
#[allow(clippy::cast_possible_truncation)] // 127 tient dans tout `usize`.
const RADIX_ENTRIES: usize = RADIX_FANOUT as usize;

use crate::BlockDeviceMut;

/// Génération écrite par la construction.
pub const BUILD_GENERATION: u64 = 1;

/// Entrée d'une arborescence à construire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// Fichier et son contenu.
    File(Vec<u8>),
    /// Fichier de `size` octets dont le contenu est lu de la source
    /// ([`ContentSource`]) sous la clé `key`, par morceaux d'au plus une
    /// étendue, au moment de l'écrire : seuls noms et tailles restent en
    /// mémoire (relecture n° 1, m1).
    Stream {
        /// Taille en octets.
        size: u64,
        /// Clé du contenu dans la source.
        key: u64,
    },
    /// Dossier.
    Dir(Dir),
}

/// Dossier à construire : entrées triées par nom (ordre des octets).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dir {
    /// Entrées.
    pub entries: BTreeMap<Vec<u8>, Entry>,
}

impl Dir {
    /// Dossier vide.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

/// Paramètres de la construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    /// Taille du volume en blocs (égale au périphérique).
    pub total_blocks: u64,
    /// UUID du volume.
    pub uuid: [u8; 16],
    /// Heure de création (ns UTC) de tous les objets et de la validation.
    pub time: u64,
    /// Réserve en blocs ; `None` : la règle de la conception (5.11).
    pub reserved_blocks: Option<u64>,
}

/// Ce que la construction a écrit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildReport {
    /// Objets créés (racine et table des domaines comprises).
    pub objects: u64,
    /// Blocs alloués (superblocs compris).
    pub used_blocks: u64,
}

/// Refus de la construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildError {
    /// Taille de volume hors bornes ou différente du périphérique.
    BadVolumeSize,
    /// Nom invalide dans l'arborescence.
    BadName,
    /// Fichier plus grand que 2³² blocs.
    FileTooLarge,
    /// Dossier de plus de 65 536 entrées.
    DirectoryTooLarge,
    /// Trop d'objets.
    TooManyObjects,
    /// Le volume est trop petit.
    NoSpace,
    /// Réserve hors bornes.
    BadReserve,
    /// Le périphérique a refusé une écriture.
    Io,
    /// Une structure n'a pas pu s'encoder (bogue : ne doit jamais arriver).
    Format(FormatError),
}

impl From<FormatError> for BuildError {
    fn from(e: FormatError) -> Self {
        Self::Format(e)
    }
}

/// Source des contenus désignés par [`Entry::Stream`].
pub trait ContentSource {
    /// Remplit `buf` des octets `offset..offset + buf.len()` du contenu
    /// `key` ; un contenu plus court que sa taille annoncée est une erreur.
    ///
    /// # Errors
    /// [`BuildError::Io`] si la source ne peut pas rendre ces octets.
    fn read(&mut self, key: u64, offset: u64, buf: &mut [u8]) -> Result<(), BuildError>;
}

/// Pas de source : tout contenu désigné est refusé.
struct NoSource;

impl ContentSource for NoSource {
    fn read(&mut self, _key: u64, _offset: u64, _buf: &mut [u8]) -> Result<(), BuildError> {
        Err(BuildError::Io)
    }
}

/// Réserve par défaut : `min(max(2 % de N, 4 096), 262 144, N / 8)`.
#[must_use]
pub fn default_reserve(total_blocks: u64) -> u64 {
    (total_blocks / 50)
        .clamp(4096, 262_144)
        .min(total_blocks / 8)
}

/// Allocateur linéaire : blocs 2, 3, … jusqu'aux miroirs.
struct Writer<'a, D> {
    dev: &'a mut D,
    next: u64,
    end: u64,
}

impl<D: BlockDeviceMut> Writer<'_, D> {
    fn alloc(&mut self, n: u64) -> Result<u64, BuildError> {
        let start = self.next;
        let end = start.checked_add(n).ok_or(BuildError::NoSpace)?;
        if end > self.end {
            return Err(BuildError::NoSpace);
        }
        self.next = end;
        Ok(start)
    }

    fn write(&mut self, at: u64, b: &Block) -> Result<(), BuildError> {
        self.dev.write_block(at, b).map_err(|_| BuildError::Io)
    }

    /// Écrit un bloc de métadonnées neuf ; rend son pointeur.
    fn meta(&mut self, b: &Block, kind: BlockKind, level: u8) -> Result<Pointer, BuildError> {
        let at = self.alloc(1)?;
        self.write(at, b)?;
        Ok(Pointer {
            block: at,
            birth: BUILD_GENERATION,
            checksum: crc32c(b),
            kind,
            level,
        })
    }

    /// Écrit les `size` octets d'un fichier en étendues de 16 blocs au
    /// plus ; `fill(offset, morceau)` rend chaque morceau d'au plus une
    /// étendue (64 Kio), dans un seul tampon réemployé.
    fn data(
        &mut self,
        size: u64,
        mut fill: impl FnMut(u64, &mut [u8]) -> Result<(), BuildError>,
    ) -> Result<Vec<Extent>, BuildError> {
        let mut out = Vec::new();
        let per = u64::from(MAX_EXTENT_BLOCKS).saturating_mul(BLOCK_SIZE_U64);
        let mut chunk = alloc::vec![0u8; usize::from(MAX_EXTENT_BLOCKS).saturating_mul(BLOCK_SIZE)];
        let mut offset = 0u64;
        let mut i = 0u64;
        while offset < size {
            let len = per.min(size.saturating_sub(offset));
            let n = usize::try_from(len).map_err(|_| BuildError::FileTooLarge)?;
            let part = chunk.get_mut(..n).ok_or(BuildError::FileTooLarge)?;
            fill(offset, part)?;
            let blocks = blocks_for(len);
            let at = self.alloc(blocks)?;
            let mut sum = ardoise_format::crc32c::Crc32c::new();
            for (j, piece) in part.chunks(BLOCK_SIZE).enumerate() {
                let mut b = [0u8; BLOCK_SIZE];
                if let Some(dst) = b.get_mut(..piece.len()) {
                    dst.copy_from_slice(piece);
                }
                sum.update(&b);
                self.write(at.saturating_add(j as u64), &b)?;
            }
            let logical = i.saturating_mul(u64::from(MAX_EXTENT_BLOCKS));
            i = i.saturating_add(1);
            offset = offset.saturating_add(len);
            out.push(Extent {
                logical: u32::try_from(logical).map_err(|_| BuildError::FileTooLarge)?,
                length: u16::try_from(blocks).map_err(|_| BuildError::FileTooLarge)?,
                physical: at,
                birth: BUILD_GENERATION,
                checksum: sum.finish(),
            });
        }
        Ok(out)
    }
}

/// Objet en attente de son nœud.
struct Pending<'t> {
    id: u64,
    parent: u64,
    entry: Node<'t>,
}

enum Node<'t> {
    File(&'t [u8]),
    Stream(u64, u64),
    Dir(&'t Dir),
    Domains(Vec<u8>),
}

/// Construit l'image de `root` sur `dev` (génération 1). Un
/// [`Entry::Stream`] y est refusé ([`BuildError::Io`]) : voir
/// [`build_with`].
///
/// # Errors
/// Voir [`BuildError`].
pub fn build<D: BlockDeviceMut>(
    dev: &mut D,
    root: &Dir,
    opts: &BuildOptions,
) -> Result<BuildReport, BuildError> {
    build_with(dev, root, opts, &mut NoSource)
}

/// Construit l'image de `root` sur `dev` (génération 1), en lisant les
/// contenus [`Entry::Stream`] de `src` au moment de les écrire.
///
/// # Errors
/// Voir [`BuildError`].
pub fn build_with<D: BlockDeviceMut>(
    dev: &mut D,
    root: &Dir,
    opts: &BuildOptions,
    src: &mut dyn ContentSource,
) -> Result<BuildReport, BuildError> {
    let total = opts.total_blocks;
    if !(MIN_VOLUME_BLOCKS..=MAX_VOLUME_BLOCKS).contains(&total) || dev.block_count() != total {
        return Err(BuildError::BadVolumeSize);
    }
    let reserved = opts
        .reserved_blocks
        .unwrap_or_else(|| default_reserve(total));
    if reserved > total / 2 {
        return Err(BuildError::BadReserve);
    }
    // Identifiants, en largeur : racine 2, puis 16, 17, …
    let mut order: Vec<Pending<'_>> = Vec::new();
    order.push(Pending {
        id: OBJ_ROOT,
        parent: 0,
        entry: Node::Dir(root),
    });
    let mut next = FIRST_USER_OBJECT;
    let mut i = 0usize;
    while let Some(p) = order.get(i) {
        let pid = p.id;
        let dir: Option<&Dir> = match p.entry {
            Node::Dir(d) => Some(d),
            _ => None,
        };
        if let Some(d) = dir {
            if d.entries.len() as u64 > MAX_DIR_ENTRIES {
                return Err(BuildError::DirectoryTooLarge);
            }
            let mut children = Vec::new();
            for (name, e) in &d.entries {
                validate_name(name).map_err(|_| BuildError::BadName)?;
                let entry = match e {
                    // Au-delà de 2³² blocs, l'étendue refuse le bloc
                    // logique (`FileTooLarge`).
                    Entry::File(c) => Node::File(c),
                    Entry::Stream { size, key } => {
                        if blocks_for(*size) > MAX_FILE_BLOCKS {
                            return Err(BuildError::FileTooLarge);
                        }
                        Node::Stream(*size, *key)
                    }
                    Entry::Dir(sub) => Node::Dir(sub),
                };
                if next >= OBJECT_ID_LIMIT {
                    return Err(BuildError::TooManyObjects);
                }
                children.push(Pending {
                    id: next,
                    parent: pid,
                    entry,
                });
                next = next.saturating_add(1);
            }
            order.extend(children);
        }
        i = i.saturating_add(1);
    }
    // Les identifiants des enfants d'un dossier sont consécutifs et suivent
    // l'ordre de ses entrées : on les retrouve sans table supplémentaire.
    let first_child: BTreeMap<u64, u64> = {
        let mut m = BTreeMap::new();
        for p in order.iter().skip(1) {
            m.entry(p.parent).or_insert(p.id);
        }
        m
    };
    let mut w = Writer {
        dev,
        next: 2,
        end: total.saturating_sub(2),
    };
    let mut table: Vec<(u64, Pointer)> = Vec::new();
    let mut usage = 0u64;
    let mut make = |w: &mut Writer<'_, D>, p: &Pending<'_>| -> Result<u64, BuildError> {
        let mut blocks = 1u64;
        let (kind, size, content) = match &p.entry {
            Node::File(c) => {
                let (size, content) = file_content(w, Source::Bytes(c), p.id, &mut blocks)?;
                (ObjectKind::File, size, content)
            }
            Node::Stream(size, key) => {
                let from = Source::Stream(*size, *key, &mut *src);
                let (size, content) = file_content(w, from, p.id, &mut blocks)?;
                (ObjectKind::File, size, content)
            }
            Node::Domains(c) => {
                let (size, content) = file_content(w, Source::Bytes(c), p.id, &mut blocks)?;
                (ObjectKind::DomainTable, size, content)
            }
            Node::Dir(d) => {
                let first = first_child.get(&p.id).copied().unwrap_or(0);
                let entries: Vec<DirEntry> = d
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(k, (name, e))| DirEntry {
                        name: name.clone(),
                        object: first.saturating_add(k as u64),
                        kind: match e {
                            Entry::File(_) | Entry::Stream { .. } => ObjectKind::File,
                            Entry::Dir(_) => ObjectKind::Directory,
                        },
                    })
                    .collect();
                let root = dir_tree(w, entries, p.id, &mut blocks)?;
                (
                    ObjectKind::Directory,
                    d.entries.len() as u64,
                    NodeContent::Directory(root),
                )
            }
        };
        let node = ObjectNode {
            id: p.id,
            generation: BUILD_GENERATION,
            kind,
            domain: 0,
            size,
            created: opts.time,
            modified: opts.time,
            parent: p.parent,
            blocks,
            content,
        };
        let ptr = w.meta(&node.encode()?, BlockKind::ObjectNode, 0)?;
        table.push((p.id, ptr));
        Ok(blocks)
    };
    for p in &order {
        usage = usage.saturating_add(make(&mut w, p)?);
    }
    // Table des domaines : un seul domaine, le système, qui compte tout
    // (elle-même comprise : un bloc, données en ligne).
    let system = Domain {
        limit: u64::MAX,
        usage: usage.saturating_add(1),
        user: 0,
        application: 0,
        kind: DomainKind::System,
    };
    let domains = Pending {
        id: OBJ_DOMAINS,
        parent: 0,
        entry: Node::Domains(system.encode().to_vec()),
    };
    make(&mut w, &domains)?;
    table.sort_by_key(|(id, _)| *id);
    let object_table = radix(&mut w, &table, next, BlockKind::ObjectTable)?;
    let (space_map, used_blocks) = space_map(&mut w, total)?;
    let sb = Superblock {
        mirror: false,
        ro_compat: 0,
        compat: 0,
        total_blocks: total,
        generation: BUILD_GENERATION,
        uuid: opts.uuid,
        object_table,
        space_map,
        next_object: next,
        commit_time: opts.time,
        reserved_blocks: reserved,
        used_blocks,
    };
    let primary = sb.encode()?;
    let mirror = Superblock { mirror: true, ..sb }.encode()?;
    w.write(sb.location(), &primary)?;
    w.write(Superblock { mirror: true, ..sb }.location(), &mirror)?;
    w.dev.flush().map_err(|_| BuildError::Io)?;
    Ok(BuildReport {
        objects: table.len() as u64,
        used_blocks,
    })
}

/// D'où vient le contenu d'un fichier.
enum Source<'a> {
    /// En mémoire.
    Bytes(&'a [u8]),
    /// Taille, clé et source.
    Stream(u64, u64, &'a mut dyn ContentSource),
}

impl Source<'_> {
    fn size(&self) -> u64 {
        match self {
            Self::Bytes(c) => c.len() as u64,
            Self::Stream(size, _, _) => *size,
        }
    }

    /// Octets `offset..offset + buf.len()`.
    fn fill(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), BuildError> {
        match self {
            Self::Bytes(c) => {
                let start = usize::try_from(offset).map_err(|_| BuildError::FileTooLarge)?;
                let end = start.saturating_add(buf.len());
                buf.copy_from_slice(c.get(start..end).ok_or(BuildError::Io)?);
                Ok(())
            }
            Self::Stream(_, key, src) => src.read(*key, offset, buf),
        }
    }
}

/// Données d'un fichier : en ligne, liste d'étendues ou arbre d'étendues.
fn file_content<D: BlockDeviceMut>(
    w: &mut Writer<'_, D>,
    mut c: Source<'_>,
    id: u64,
    blocks: &mut u64,
) -> Result<(u64, NodeContent), BuildError> {
    let size = c.size();
    if size <= MAX_INLINE as u64 {
        let mut data =
            alloc::vec![0u8; usize::try_from(size).map_err(|_| BuildError::FileTooLarge)?];
        c.fill(0, &mut data)?;
        return Ok((size, NodeContent::Inline(data)));
    }
    let extents = w.data(size, |offset, buf| c.fill(offset, buf))?;
    *blocks = blocks.saturating_add(blocks_for(size));
    if extents.len() <= MAX_NODE_EXTENTS {
        return Ok((size, NodeContent::Extents(extents)));
    }
    // Arbre d'étendues, de bas en haut : feuilles de 127, internes de 101.
    let mut level = 0u8;
    let mut nodes: Vec<(u32, Pointer)> = Vec::new();
    for chunk in balanced(&extents, EXTENT_LEAF_MAX) {
        let key = chunk.first().map_or(0, |e| e.logical);
        let b = ExtentNode::Leaf(chunk.to_vec()).encode(id, BUILD_GENERATION, 0)?;
        nodes.push((key, w.meta(&b, BlockKind::ExtentTree, 0)?));
        *blocks = blocks.saturating_add(1);
    }
    while nodes.len() > 1 {
        level = level.saturating_add(1);
        let mut up = Vec::new();
        // Groupes égalisés : un nœud interne a au moins deux enfants (5.10).
        for chunk in balanced(&nodes, EXTENT_INNER_MAX) {
            let key = chunk.first().map_or(0, |(k, _)| *k);
            let b = ExtentNode::Inner(chunk.to_vec()).encode(id, BUILD_GENERATION, level)?;
            up.push((key, w.meta(&b, BlockKind::ExtentTree, level)?));
            *blocks = blocks.saturating_add(1);
        }
        nodes = up;
    }
    let root = nodes
        .first()
        .map(|(_, p)| *p)
        .ok_or(BuildError::FileTooLarge)?;
    Ok((size, NodeContent::ExtentTree(root)))
}

/// Arbre de dossier, de bas en haut ; nœuds remplis tant que la place le
/// permet.
fn dir_tree<D: BlockDeviceMut>(
    w: &mut Writer<'_, D>,
    entries: Vec<DirEntry>,
    id: u64,
    blocks: &mut u64,
) -> Result<Option<Pointer>, BuildError> {
    if entries.is_empty() {
        return Ok(None);
    }
    let mut nodes: Vec<(Vec<u8>, Pointer)> = Vec::new();
    for group in pack(entries, |e| dir_leaf_entry_size(e.name.len())) {
        let key = group.first().map(|e| e.name.clone()).unwrap_or_default();
        let b = DirNode::Leaf(group).encode(id, BUILD_GENERATION, 0)?;
        nodes.push((key, w.meta(&b, BlockKind::DirTree, 0)?));
        *blocks = blocks.saturating_add(1);
    }
    let mut level = 0u8;
    while nodes.len() > 1 {
        level = level.saturating_add(1);
        let mut up = Vec::new();
        for group in at_least_two(pack(nodes, |(k, _)| dir_inner_entry_size(k.len()))) {
            let key = group.first().map(|(k, _)| k.clone()).unwrap_or_default();
            let b = DirNode::Inner(group).encode(id, BUILD_GENERATION, level)?;
            up.push((key, w.meta(&b, BlockKind::DirTree, level)?));
            *blocks = blocks.saturating_add(1);
        }
        nodes = up;
    }
    Ok(nodes.first().map(|(_, p)| *p))
}

/// `items` en `ceil(n / max)` groupes successifs de tailles égales à un
/// près : chacun en a au moins deux dès que `n > max ≥ 2`.
fn balanced<T>(items: &[T], max: usize) -> impl Iterator<Item = &[T]> {
    let groups = items.len().div_ceil(max.max(1)).max(1);
    // `groups` ≥ 1 : division et reste ne peuvent pas échouer.
    let per = items.len().checked_div(groups).unwrap_or(0);
    let extra = items.len().checked_rem(groups).unwrap_or(0);
    let mut rest = items;
    (0..groups).map(move |g| {
        let n = per.saturating_add(usize::from(g < extra)).min(rest.len());
        let (head, tail) = rest.split_at(n);
        rest = tail;
        head
    })
}

/// Un dernier groupe d'un seul élément reçoit le dernier élément du groupe
/// précédent : un nœud interne a au moins deux enfants (5.10). Les deux
/// tiennent dans un nœud (deux entrées internes font au plus 578 octets) et
/// le groupe précédent, qui a débordé, en garde au moins treize.
fn at_least_two<T>(mut groups: Vec<Vec<T>>) -> Vec<Vec<T>> {
    let n = groups.len();
    if n >= 2 && groups.last().is_some_and(|g| g.len() == 1) {
        let moved = groups.get_mut(n.saturating_sub(2)).and_then(Vec::pop);
        if let (Some(m), Some(last)) = (moved, groups.last_mut()) {
            last.insert(0, m);
        }
    }
    groups
}

/// Groupes successifs dont la taille cumulée tient dans un nœud.
fn pack<T>(items: Vec<T>, size: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut used = 0usize;
    for it in items {
        let s = size(&it);
        if !cur.is_empty() && used.saturating_add(s) > NODE_SPACE {
            out.push(core::mem::take(&mut cur));
            used = 0;
        }
        used = used.saturating_add(s);
        cur.push(it);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Radix de hauteur minimale couvrant les indices `< limit` ; `leaves`
/// triées par indice. Rend la racine.
fn radix<D: BlockDeviceMut>(
    w: &mut Writer<'_, D>,
    leaves: &[(u64, Pointer)],
    limit: u64,
    kind: BlockKind,
) -> Result<Pointer, BuildError> {
    let height = radix_height_for(limit.max(1));
    let mut level_entries: Vec<(u64, Pointer)> = leaves.to_vec();
    let mut root = None;
    for level in 0..height {
        let mut groups: BTreeMap<u64, Vec<Option<Pointer>>> = BTreeMap::new();
        for (index, p) in &level_entries {
            let g = groups
                .entry(index / RADIX_FANOUT)
                .or_insert_with(|| alloc::vec![None; RADIX_ENTRIES]);
            if let Some(slot) = usize::try_from(index % RADIX_FANOUT)
                .ok()
                .and_then(|s| g.get_mut(s))
            {
                *slot = Some(*p);
            }
        }
        let mut next = Vec::new();
        for (g, entries) in groups {
            // Position : premier indice couvert, g × 127^(niveau + 1).
            let position = g.saturating_mul(radix_capacity(level.saturating_add(1)));
            let b = encode_radix(&entries, kind, level, position, BUILD_GENERATION)?;
            let ptr = w.meta(&b, kind, level)?;
            next.push((g, ptr));
        }
        root = next.first().map(|(_, p)| *p);
        level_entries = next;
    }
    root.ok_or(BuildError::NoSpace)
}

/// Carte d'espace : blocs alloués = 0, 1, `[2, fin)` (les blocs de la
/// carte compris), N − 2, N − 1. Rend sa racine et le nombre de blocs
/// alloués.
fn space_map<D: BlockDeviceMut>(
    w: &mut Writer<'_, D>,
    total: u64,
) -> Result<(Pointer, u64), BuildError> {
    let leaves_count = total.div_ceil(BITMAP_BITS);
    let height = radix_height_for(leaves_count);
    // Point fixe : les blocs de la carte sont alloués après les autres et
    // doivent eux-mêmes être marqués.
    let mut extra = 0u64;
    loop {
        let end = w.next.saturating_add(extra);
        let need = map_blocks(end, total, height);
        if need == extra {
            break;
        }
        extra = need;
    }
    let end = w.next.saturating_add(extra);
    if end > w.end {
        return Err(BuildError::NoSpace);
    }
    let used = end.saturating_add(2);
    let mut leaves: Vec<(u64, Pointer)> = Vec::new();
    for leaf in leaf_set(end, total) {
        let mut b = [0u8; BLOCK_SIZE];
        let base = leaf.saturating_mul(BITMAP_BITS);
        let rel = |blk: u64| blk.saturating_sub(base);
        bitmap_set_range(&mut b, 0, rel(end));
        // Les deux miroirs peuvent tomber dans deux feuilles différentes
        // (N − 1 multiple de 32 512) : chaque feuille pose ceux qu'elle
        // couvre (`bitmap_set` ignore un bit hors de la feuille).
        for blk in [total.saturating_sub(2), total.saturating_sub(1)] {
            if let Some(i) = blk.checked_sub(base) {
                bitmap_set(&mut b, i, true);
            }
        }
        seal_bitmap(&mut b, leaf, BUILD_GENERATION)?;
        leaves.push((leaf, w.meta(&b, BlockKind::Bitmap, 0)?));
    }
    let root = radix(w, &leaves, leaves_count, BlockKind::SpaceMap)?;
    if w.next != end {
        return Err(BuildError::Format(FormatError::NodeOverflow));
    }
    Ok((root, used))
}

/// Feuilles de la carte qui ont au moins un bit à 1.
fn leaf_set(end: u64, total: u64) -> Vec<u64> {
    let mut v: Vec<u64> = (0..end.div_ceil(BITMAP_BITS)).collect();
    for blk in [total.saturating_sub(2), total.saturating_sub(1)] {
        let leaf = blk / BITMAP_BITS;
        if v.last() < Some(&leaf) {
            v.push(leaf);
        }
    }
    v
}

/// Blocs de la carte (feuilles et radix) si les blocs `[0, end)` et les
/// deux derniers sont alloués.
fn map_blocks(end: u64, total: u64, height: u8) -> u64 {
    let mut indices = leaf_set(end, total);
    let mut count = indices.len() as u64;
    for _ in 0..height {
        let mut up: Vec<u64> = indices.iter().map(|i| i / RADIX_FANOUT).collect();
        up.dedup();
        if up.is_empty() {
            up.push(0);
        }
        count = count.saturating_add(up.len() as u64);
        indices = up;
    }
    count
}
