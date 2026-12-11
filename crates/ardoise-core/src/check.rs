//! Vérification complète d'un volume monté (`ardoise check`).
//!
//! Parcours itératif (piles explicites, jamais de récursion) de tout ce que
//! le superbloc désigne : table des objets, nœuds, arbres, données (sommes
//! relues), carte d'espace. Vérifie en plus ce qu'une lecture isolée ne peut
//! pas voir : bloc atteint deux fois, objet orphelin ou en cycle, parents,
//! comptes de blocs des objets et des domaines, nombre d'entrées des
//! dossiers, carte d'espace exacte. Travail borné par un budget de blocs,
//! mémoire bornée par un plafond d'objets.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, DOMAIN_SIZE, DirEntry, DirNode, Domain, Extent,
    ExtentNode, FIRST_USER_OBJECT, FormatError, MAX_DOMAINS, NodeContent, OBJ_DOMAINS, OBJ_ROOT,
    ObjectKind, ObjectNode, Pointer, RADIX_FANOUT, bitmap_count, bitmap_get, bitmap_set,
    blocks_for, check_extent_order, positions, radix_entry, validate_domains,
};

use crate::fs::{check_bounds, corrupt};
use crate::{BlockDevice, Budget, Error, Filesystem};

/// Plafonds d'une vérification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckLimits {
    /// Blocs lus au plus.
    pub max_blocks_read: u64,
    /// Objets suivis au plus (mémoire).
    pub max_objects: u64,
    /// Erreurs rapportées au plus.
    pub max_errors: usize,
}

impl Default for CheckLimits {
    fn default() -> Self {
        Self {
            max_blocks_read: 1 << 34,
            max_objects: 1 << 24,
            max_errors: 100,
        }
    }
}

/// Résultat d'une vérification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Erreurs trouvées (au plus `max_errors`).
    pub errors: Vec<Error>,
    /// D'autres erreurs ont été tues.
    pub truncated: bool,
    /// Objets de la table.
    pub objects: u64,
    /// Fichiers.
    pub files: u64,
    /// Dossiers (racine comprise).
    pub directories: u64,
    /// Octets de données des fichiers.
    pub bytes: u64,
    /// Blocs atteints depuis le superbloc (superblocs compris).
    pub used_blocks: u64,
    /// Blocs lus.
    pub blocks_read: u64,
}

struct Ctx<'a, D> {
    fs: &'a Filesystem<D>,
    budget: Budget,
    limits: CheckLimits,
    report: CheckReport,
    reachable: BTreeSet<u64>,
}

impl<D: BlockDevice> Ctx<'_, D> {
    fn error(&mut self, e: Error) {
        if self.report.errors.len() < self.limits.max_errors {
            self.report.errors.push(e);
        } else {
            self.report.truncated = true;
        }
    }

    /// Marque `[start, start + len)` comme atteint ; un bloc déjà atteint est
    /// une erreur.
    fn mark(&mut self, start: u64, len: u64, object: u64) {
        for b in start..start.saturating_add(len) {
            if !self.reachable.insert(b) {
                self.error(corrupt(b, object)(FormatError::SharedBlock));
                return;
            }
        }
    }

    fn meta(
        &mut self,
        ptr: &Pointer,
        kind: BlockKind,
        level: u8,
        object: u64,
    ) -> Result<Block, Error> {
        let b = self
            .fs
            .read_meta(ptr, kind, level, object, &mut self.budget)?;
        self.mark(ptr.block, 1, object);
        Ok(b)
    }
}

/// Vérifie tout le volume monté.
pub fn check<D: BlockDevice>(fs: &Filesystem<D>, limits: &CheckLimits) -> CheckReport {
    let mut c = Ctx {
        fs,
        budget: Budget::new(limits.max_blocks_read),
        limits: *limits,
        report: CheckReport::default(),
        reachable: BTreeSet::new(),
    };
    let sb = *fs.superblock();
    for p in positions(sb.total_blocks) {
        c.reachable.insert(p);
    }
    if let Err(e) = run(&mut c) {
        c.error(e);
    }
    c.report.used_blocks = c.reachable.len() as u64;
    c.report.blocks_read = c.budget.used();
    c.report
}

fn run<D: BlockDevice>(c: &mut Ctx<'_, D>) -> Result<(), Error> {
    let sb = *c.fs.superblock();
    // 1. Table des objets.
    let table = radix_walk(
        c,
        &sb.object_table,
        BlockKind::ObjectTable,
        BlockKind::ObjectNode,
        0,
    )?;
    // 2. Chaque objet : nœud, contenu, données.
    let mut nodes: BTreeMap<u64, ObjectNode> = BTreeMap::new();
    let mut edges: Vec<(u64, DirEntry)> = Vec::new();
    for (id, ptr) in &table {
        let id = *id;
        if id == 0 || (id > OBJ_ROOT && id < FIRST_USER_OBJECT) || id >= sb.next_object {
            c.error(corrupt(ptr.block, id)(FormatError::BadObjectId));
            continue;
        }
        let node = match c.fs.node_at(ptr, id, &mut c.budget) {
            Ok(n) => n,
            Err(e) => {
                c.error(e);
                continue;
            }
        };
        c.mark(ptr.block, 1, id);
        match object(c, &node, &mut edges) {
            Ok(()) => {}
            Err(e) => c.error(e),
        }
        nodes.insert(id, node);
    }
    c.report.objects = table.len() as u64;
    structure(c, &nodes, &edges);
    domains(c, &nodes);
    // 3. Carte d'espace.
    space_map(c)
}

/// Parcours d'un radix : feuilles rendues par indice, blocs marqués.
fn radix_walk<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    root: &Pointer,
    kind: BlockKind,
    leaf_kind: BlockKind,
    object: u64,
) -> Result<Vec<(u64, Pointer)>, Error> {
    let mut out = Vec::new();
    let mut stack = alloc::vec![(*root, root.level, 0u64)];
    while let Some((ptr, level, base)) = stack.pop() {
        let b = match c.meta(&ptr, kind, level, object) {
            Ok(b) => b,
            Err(Error::WorkLimit) => return Err(Error::WorkLimit),
            Err(e) => {
                c.error(e);
                continue;
            }
        };
        for i in (0..RADIX_FANOUT).rev() {
            let index = base.saturating_mul(RADIX_FANOUT).saturating_add(i);
            match radix_entry(&b, i) {
                Ok(None) => {}
                Ok(Some(p)) => match level.checked_sub(1) {
                    Some(l) => stack.push((p, l, index)),
                    None => {
                        if let Err(e) = p.check(&c.fs.volume(), leaf_kind, 0) {
                            c.error(corrupt(ptr.block, object)(e));
                        } else {
                            if out.len() as u64 >= c.limits.max_objects {
                                return Err(Error::WorkLimit);
                            }
                            out.push((index, p));
                        }
                    }
                },
                Err(e) => c.error(corrupt(ptr.block, object)(e)),
            }
        }
    }
    out.sort_by_key(|(i, _)| *i);
    Ok(out)
}

/// Contenu d'un objet : arbres parcourus, données relues, blocs comptés.
fn object<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    node: &ObjectNode,
    edges: &mut Vec<(u64, DirEntry)>,
) -> Result<(), Error> {
    let id = node.id;
    let mut blocks = 1u64;
    match &node.content {
        NodeContent::Directory(root) => {
            c.report.directories = c.report.directories.saturating_add(1);
            let mut count = 0u64;
            if let Some(root) = root {
                let (entries, tree) = dir_walk(c, root, id)?;
                blocks = blocks.saturating_add(tree);
                count = entries.len() as u64;
                edges.extend(entries.into_iter().map(|e| (id, e)));
            }
            if count != node.size {
                c.error(corrupt(0, id)(FormatError::EntryCountMismatch));
            }
        }
        content => {
            if node.kind == ObjectKind::File {
                c.report.files = c.report.files.saturating_add(1);
                c.report.bytes = c.report.bytes.saturating_add(node.size);
            }
            let extents = match content {
                NodeContent::Extents(list) => list.clone(),
                NodeContent::ExtentTree(root) => {
                    let (list, tree) = extent_walk(c, root, node)?;
                    blocks = blocks.saturating_add(tree);
                    list
                }
                _ => Vec::new(),
            };
            check_extent_order(&extents, blocks_for(node.size)).map_err(corrupt(0, id))?;
            for e in &extents {
                blocks = blocks.saturating_add(u64::from(e.length));
                match c.fs.read_extent(e, id, &mut c.budget) {
                    Ok(_) => c.mark(e.physical, u64::from(e.length), id),
                    Err(Error::WorkLimit) => return Err(Error::WorkLimit),
                    Err(err) => {
                        c.error(err);
                        if e.check(&c.fs.volume()).is_ok() {
                            c.mark(e.physical, u64::from(e.length), id);
                        }
                    }
                }
            }
        }
    }
    if blocks != node.blocks {
        c.error(corrupt(0, id)(FormatError::UsageMismatch));
    }
    Ok(())
}

/// Parcours complet d'un arbre d'étendues : étendues dans l'ordre, nombre
/// de nœuds.
fn extent_walk<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    root: &Pointer,
    node: &ObjectNode,
) -> Result<(Vec<Extent>, u64), Error> {
    let id = node.id;
    let mut out = Vec::new();
    let mut nodes = 0u64;
    // Chaque sous-arbre reçoit ses bornes `[basse, haute)` en blocs
    // logiques, comme à la lecture (`tree_next_extent`).
    let mut stack: Vec<(Pointer, u8, u64, Option<u64>)> = alloc::vec![(*root, root.level, 0, None)];
    while let Some((ptr, level, lower, upper)) = stack.pop() {
        let b = c.meta(&ptr, BlockKind::ExtentTree, level, id)?;
        nodes = nodes.saturating_add(1);
        let bad = corrupt(ptr.block, id);
        let (h, en) = ExtentNode::decode(&b).map_err(&bad)?;
        h.check(&ptr, id).map_err(&bad)?;
        match en {
            ExtentNode::Inner(list) => {
                let keys: Vec<u64> = list.iter().map(|(k, _)| u64::from(*k)).collect();
                check_bounds(&keys, &lower, upper.as_ref()).map_err(&bad)?;
                for (i, (key, child)) in list.into_iter().enumerate().rev() {
                    let next = keys.get(i.saturating_add(1)).copied();
                    stack.push((
                        child,
                        level.saturating_sub(1),
                        u64::from(key),
                        next.or(upper),
                    ));
                }
            }
            ExtentNode::Leaf(list) => {
                let hi = upper.unwrap_or(u64::MAX);
                if list
                    .iter()
                    .any(|e| u64::from(e.logical) < lower || e.logical_end() > hi)
                {
                    return Err(bad(FormatError::ExtentBeyondSize));
                }
                out.extend(list);
            }
        }
    }
    Ok((out, nodes))
}

/// Nœud de dossier à visiter : pointeur, niveau, bornes basse et haute.
type DirTask = (Pointer, u8, Vec<u8>, Option<Vec<u8>>);

/// Parcours complet d'un arbre de dossier : entrées dans l'ordre (vérifié
/// strictement croissant d'une feuille à l'autre), nombre de nœuds.
fn dir_walk<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    root: &Pointer,
    id: u64,
) -> Result<(Vec<DirEntry>, u64), Error> {
    let mut out: Vec<DirEntry> = Vec::new();
    let mut nodes = 0u64;
    // Chaque sous-arbre reçoit ses bornes `[basse, haute)`, comme à la
    // lecture (`dir_descend`) ; clés triées dans chaque nœud (décodage) et
    // intervalles disjoints : l'ordre d'une feuille à l'autre en découle.
    let mut stack: Vec<DirTask> = alloc::vec![(*root, root.level, Vec::new(), None)];
    while let Some((ptr, level, lower, upper)) = stack.pop() {
        let b = c.meta(&ptr, BlockKind::DirTree, level, id)?;
        nodes = nodes.saturating_add(1);
        let bad = corrupt(ptr.block, id);
        let (h, dn) = DirNode::decode(&b).map_err(&bad)?;
        h.check(&ptr, id).map_err(&bad)?;
        match dn {
            DirNode::Inner(list) => {
                let keys: Vec<Vec<u8>> = list.iter().map(|(k, _)| k.clone()).collect();
                check_bounds(&keys, lower.as_slice(), upper.as_deref()).map_err(&bad)?;
                for (i, (key, child)) in list.into_iter().enumerate().rev() {
                    let next = keys
                        .get(i.saturating_add(1))
                        .cloned()
                        .or_else(|| upper.clone());
                    stack.push((child, level.saturating_sub(1), key, next));
                }
            }
            DirNode::Leaf(list) => {
                let keys: Vec<&[u8]> = list.iter().map(|e| e.name.as_slice()).collect();
                check_bounds(&keys, lower.as_slice(), upper.as_deref()).map_err(&bad)?;
                out.extend(list);
            }
        }
    }
    Ok((out, nodes))
}

/// Arbre des objets : chaque objet ordinaire désigné par une seule entrée,
/// genre et parent concordants, tout atteint depuis la racine.
fn structure<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    nodes: &BTreeMap<u64, ObjectNode>,
    edges: &[(u64, DirEntry)],
) {
    for required in [OBJ_DOMAINS, OBJ_ROOT] {
        if !nodes.contains_key(&required) {
            c.error(corrupt(0, required)(FormatError::MissingObject));
        }
    }
    let mut children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut referenced: BTreeSet<u64> = BTreeSet::new();
    for (dir, e) in edges {
        if !referenced.insert(e.object) {
            c.error(corrupt(0, e.object)(FormatError::OrphanObject));
            continue;
        }
        match nodes.get(&e.object) {
            None => c.error(corrupt(0, e.object)(FormatError::MissingObject)),
            Some(n) => {
                if n.kind != e.kind {
                    c.error(corrupt(0, e.object)(FormatError::BadObjectKind));
                } else if n.parent != *dir {
                    c.error(corrupt(0, e.object)(FormatError::BadParent));
                } else {
                    children.entry(*dir).or_default().push(e.object);
                }
            }
        }
    }
    // Largeur depuis la racine : chaque objet vu une fois.
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut queue = alloc::vec![OBJ_ROOT];
    seen.insert(OBJ_ROOT);
    while let Some(d) = queue.pop() {
        for &child in children.get(&d).map(Vec::as_slice).unwrap_or(&[]) {
            if seen.insert(child) {
                queue.push(child);
            }
        }
    }
    for &id in nodes.keys() {
        if id >= FIRST_USER_OBJECT && !seen.contains(&id) {
            c.error(corrupt(0, id)(FormatError::OrphanObject));
        }
    }
}

/// Domaines : chaque objet dans un domaine existant, usage = somme des
/// blocs comptés.
fn domains<D: BlockDevice>(c: &mut Ctx<'_, D>, nodes: &BTreeMap<u64, ObjectNode>) {
    let Some(table) = nodes.get(&OBJ_DOMAINS) else {
        return;
    };
    // Au plus 32 768 domaines (5.12), enregistrements entiers.
    let len = usize::try_from(table.size).unwrap_or(usize::MAX);
    let max = usize::try_from(MAX_DOMAINS)
        .unwrap_or(0)
        .saturating_mul(DOMAIN_SIZE);
    if len > max || len % DOMAIN_SIZE != 0 {
        c.error(corrupt(0, OBJ_DOMAINS)(FormatError::BadSize));
        return;
    }
    let mut raw = alloc::vec![0u8; len];
    // `raw` a la taille de la table : la lecture le remplit en entier.
    if let Err(e) = c.fs.read_content(table, 0, &mut raw, &mut c.budget) {
        return c.error(e);
    }
    let mut list = Vec::new();
    for chunk in raw.chunks_exact(DOMAIN_SIZE) {
        let mut a = [0u8; DOMAIN_SIZE];
        a.copy_from_slice(chunk);
        match Domain::decode(&a) {
            Ok(d) => list.push(d),
            Err(e) => return c.error(corrupt(0, OBJ_DOMAINS)(e)),
        }
    }
    if let Err(e) = validate_domains(&list) {
        return c.error(corrupt(0, OBJ_DOMAINS)(e));
    }
    let mut usage = alloc::vec![0u64; list.len()];
    for n in nodes.values() {
        match usize::try_from(n.domain)
            .ok()
            .and_then(|i| usage.get_mut(i))
        {
            Some(u) => *u = u.saturating_add(n.blocks),
            None => c.error(corrupt(0, n.id)(FormatError::UnknownDomain)),
        }
    }
    for (d, u) in list.iter().zip(&usage) {
        if d.usage != *u {
            c.error(corrupt(0, OBJ_DOMAINS)(FormatError::UsageMismatch));
        }
    }
}

/// Carte d'espace : bits à 1 exactement sur les blocs atteints.
fn space_map<D: BlockDevice>(c: &mut Ctx<'_, D>) -> Result<(), Error> {
    let sb = *c.fs.superblock();
    let leaves = radix_walk(c, &sb.space_map, BlockKind::SpaceMap, BlockKind::Bitmap, 0)?;
    let mut bitmaps: BTreeMap<u64, Block> = BTreeMap::new();
    for (index, ptr) in &leaves {
        match c.meta(ptr, BlockKind::Bitmap, 0, 0) {
            Ok(b) => {
                bitmaps.insert(*index, b);
            }
            Err(Error::WorkLimit) => return Err(Error::WorkLimit),
            Err(e) => c.error(e),
        }
    }
    let mismatch = corrupt(0, 0)(FormatError::SpaceMapMismatch);
    let mut set = 0u64;
    for (index, b) in &bitmaps {
        set = set.saturating_add(bitmap_count(b));
        let base = index.saturating_mul(BITMAP_BITS);
        let mut want = [0u8; BLOCK_SIZE];
        // Les blocs atteints sont tous < N (pointeurs et étendues vérifiés).
        for blk in c.reachable.range(base..base.saturating_add(BITMAP_BITS)) {
            bitmap_set(&mut want, blk.saturating_sub(base), true);
        }
        if want != *b {
            let first = (0..BITMAP_BITS)
                .find(|&i| bitmap_get(&want, i) != bitmap_get(b, i))
                .unwrap_or(0);
            c.error(corrupt(base.saturating_add(first), 0)(
                FormatError::SpaceMapMismatch,
            ));
            return Ok(());
        }
    }
    // Blocs atteints dans une feuille absente (« tous libres »).
    if c.reachable
        .iter()
        .any(|b| !bitmaps.contains_key(&(b / BITMAP_BITS)))
    {
        c.error(mismatch);
        return Ok(());
    }
    // Chaque feuille égale les blocs atteints qu'elle couvre et aucun bloc
    // atteint n'est hors des feuilles : `set` est le nombre de blocs atteints.
    if set != sb.used_blocks {
        c.error(mismatch);
    }
    Ok(())
}
