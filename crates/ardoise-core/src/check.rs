//! Vérification complète d'un volume monté (`ardoise check`), en flux.
//!
//! Parcours itératif (piles explicites, jamais de récursion) de tout ce que
//! le superbloc désigne : table des objets, nœuds, arbres, données (sommes
//! relues), carte d'espace. Vérifie en plus ce qu'une lecture isolée ne peut
//! pas voir : bloc atteint deux fois, objet orphelin ou en cycle, parents,
//! comptes de blocs des objets et des domaines, nombre d'entrées des
//! dossiers, carte d'espace exacte.
//!
//! **Travail et mémoire bornés par compteur, indépendamment de l'image** :
//!
//! - une carte de bits « atteint », un bit par bloc, tenue par fenêtres de
//!   32 512 blocs (4 064 octets, celles des feuilles de la carte d'espace)
//!   créées au premier bloc atteint qu'elles couvrent : au plus N / 8
//!   octets, et au plus une fenêtre par bloc réellement lu ; chaque bloc est
//!   marqué **avant** d'être lu, un bloc atteint deux fois est signalé
//!   (`SharedBlock`) sans être relu ni parcouru ; aucun graphe partagé ne
//!   peut donc multiplier le travail ;
//! - une fiche de 24 octets par objet de la table et de 40 par dossier, plus
//!   32 octets par domaine : chaque fiche correspond à un bloc réellement lu
//!   (un nœud d'objet, un enregistrement de la table des domaines) ;
//! - des piles et des tampons de taille constante (au plus 7 niveaux de
//!   radix, 8 niveaux d'arbre B+, une étendue de 64 Kio).
//!
//! La mémoire est débitée d'un compteur avant chaque allocation
//! ([`CheckLimits::max_memory`], [`Error::MemoryLimit`]) ; les blocs lus,
//! d'un budget qui ne dépasse jamais 2 N + 4 096 (chaque bloc atteint est lu
//! une fois, les nœuds de dossier et les blocs de radix de la carte deux
//! fois, la table des domaines deux fois).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, DOMAIN_SIZE, DirNode, Domain, Extent, ExtentNode,
    FIRST_USER_OBJECT, FormatError, KeyTable, MAX_DOMAINS, NodeContent, OBJ_DOMAINS, OBJ_KEYS,
    OBJ_ROOT, ObjectKind, ObjectNode, Pointer, RADIX_FANOUT, RO_COMPAT_OBJECT_COUNTS, SlotKind,
    blocks_for, check_bitmap, check_domain, check_radix, positions, radix_capacity, radix_entry,
    validate_stored_name,
};
use onyx_crypto::KdfParams;

use crate::fs::{check_bounds, corrupt};
use crate::{BlockDevice, Budget, Error, Filesystem};

/// Plafonds d'une vérification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckLimits {
    /// Blocs lus au plus ; la vérification se plafonne en outre d'elle-même
    /// à 2 N + 4 096, qui suffit à tout volume sain.
    pub max_blocks_read: u64,
    /// Octets de mémoire de travail au plus (carte des blocs atteints,
    /// fiches des objets, des dossiers et des domaines).
    pub max_memory: u64,
    /// Erreurs rapportées au plus.
    pub max_errors: usize,
}

impl Default for CheckLimits {
    fn default() -> Self {
        Self {
            max_blocks_read: u64::MAX,
            max_memory: 1 << 30,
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
    /// Octets de mémoire de travail débités au plus fort.
    pub memory: u64,
}

/// Octets d'une fenêtre de la carte des blocs atteints : 32 512 bits, la
/// fenêtre d'une feuille de la carte d'espace.
const WINDOW: usize = (BITMAP_BITS / 8) as usize;
/// Mémoire débitée par fenêtre (contenu et nœud de l'arbre qui la range).
const WINDOW_COST: u64 = WINDOW as u64 + 64;

/// Mémoire de travail d'une vérification, au plus, pour un volume de
/// `total_blocks` blocs dont `blocks` sont atteints, `objects` objets,
/// `dirs` dossiers et `domains` domaines : la carte des blocs atteints, puis
/// 24 octets par objet, 40 par dossier et 32 par domaine (doublés au pire par
/// la croissance des tableaux), plus une constante.
#[must_use]
pub fn memory_bound(total_blocks: u64, blocks: u64, objects: u64, dirs: u64, domains: u64) -> u64 {
    let windows = total_blocks.div_ceil(BITMAP_BITS).min(blocks);
    windows
        .saturating_mul(WINDOW_COST)
        .saturating_add(objects.saturating_mul(48))
        .saturating_add(dirs.saturating_mul(80))
        .saturating_add(domains.saturating_mul(64))
}

/// Fiche d'un objet de la table.
#[derive(Clone, Copy, Debug)]
struct Rec {
    id: u64,
    parent: u64,
    kind: ObjectKind,
    /// Domaine du nœud, et s'il est scellé (nonce d'objet posé) : ce qu'un
    /// dossier aux noms scellés exige de ce qu'il tient (0.21.7).
    domain: u32,
    sealed: bool,
    /// Désigné par une entrée de dossier.
    referenced: bool,
    /// Parcours des parents : 0 inconnu, 1 en cours, 2 atteint depuis la
    /// racine, 3 non atteint.
    state: u8,
}

/// Fiche d'un dossier, parcouru après la table.
#[derive(Clone, Copy, Debug)]
struct DirRec {
    id: u64,
    node: Pointer,
}

/// Domaine : usage annoncé, usage recompté ; objets annoncés, objets
/// recomptés (0.18.0).
#[derive(Clone, Copy, Debug)]
struct DomRec {
    declared: u64,
    counted: u64,
    declared_objects: u64,
    counted_objects: u64,
    /// Version de clé d'un domaine chiffré (0.19.0).
    key_version: Option<u32>,
}

struct Ctx<'a, D> {
    fs: &'a Filesystem<D>,
    budget: Budget,
    limits: CheckLimits,
    memory: u64,
    report: CheckReport,
    /// Un bit par bloc du volume : atteint ; par fenêtres de 32 512 blocs.
    visited: BTreeMap<u64, Box<[u8; WINDOW]>>,
    objects: Vec<Rec>,
    dirs: Vec<DirRec>,
    domains: Option<Vec<DomRec>>,
    /// Version de la table des clés, une fois lue (`Some(None)` : table
    /// vide).
    key_version: Option<Option<u32>>,
}

impl<D: BlockDevice> Ctx<'_, D> {
    fn error(&mut self, e: Error) {
        if self.report.errors.len() < self.limits.max_errors {
            self.report.errors.push(e);
        } else {
            self.report.truncated = true;
        }
    }

    /// Débite `bytes` octets du plafond de mémoire.
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        let m = self.memory.saturating_add(bytes);
        if m > self.limits.max_memory {
            return Err(Error::MemoryLimit);
        }
        self.memory = m;
        Ok(())
    }

    /// Agrandit `v` d'une place si elle est pleine, en débitant la capacité
    /// ajoutée (doublement : la capacité reste au plus le double du
    /// contenu).
    fn room<T>(&mut self, len: usize, cap: usize) -> Result<usize, Error> {
        if len < cap {
            return Ok(0);
        }
        let more = cap.max(4);
        let bytes = (more as u64).saturating_mul(core::mem::size_of::<T>() as u64);
        self.charge(bytes)?;
        Ok(more)
    }

    fn push_object(&mut self, r: Rec) -> Result<(), Error> {
        let more = self.room::<Rec>(self.objects.len(), self.objects.capacity())?;
        self.objects.reserve_exact(more);
        self.objects.push(r);
        Ok(())
    }

    fn push_dir(&mut self, r: DirRec) -> Result<(), Error> {
        let more = self.room::<DirRec>(self.dirs.len(), self.dirs.capacity())?;
        self.dirs.reserve_exact(more);
        self.dirs.push(r);
        Ok(())
    }

    fn is_visited(&self, b: u64) -> bool {
        let (w, byte, mask) = place(b);
        self.visited
            .get(&w)
            .and_then(|win| win.get(byte))
            .is_some_and(|x| x & mask != 0)
    }

    fn set_visited(&mut self, b: u64) -> Result<(), Error> {
        let (w, byte, mask) = place(b);
        if !self.visited.contains_key(&w) {
            self.charge(WINDOW_COST)?;
            self.visited.insert(w, Box::new([0u8; WINDOW]));
        }
        if let Some(x) = self.visited.get_mut(&w).and_then(|win| win.get_mut(byte)) {
            *x |= mask;
        }
        Ok(())
    }

    /// Marque `[start, start + len)` comme atteint, **avant** toute lecture.
    /// Si l'un des blocs l'est déjà, rien n'est marqué, l'erreur est notée et
    /// la fonction rend faux : l'appelant ne lit ni ne parcourt ce qui suit.
    /// Les appelants ont vérifié que les blocs sont dans le volume.
    fn mark(&mut self, start: u64, len: u64, object: u64) -> Result<bool, Error> {
        let end = start.saturating_add(len);
        if let Some(b) = (start..end).find(|&b| self.is_visited(b)) {
            self.error(corrupt(b, object)(FormatError::SharedBlock));
            return Ok(false);
        }
        for b in start..end {
            self.set_visited(b)?;
        }
        Ok(true)
    }

    /// Lit et vérifie un bloc de métadonnées après l'avoir marqué ; `None`
    /// (erreur notée) s'il est partagé ou fautif. Seuls `WorkLimit` et
    /// `MemoryLimit` interrompent la vérification.
    fn meta(
        &mut self,
        ptr: &Pointer,
        kind: BlockKind,
        level: u8,
        object: u64,
    ) -> Result<Option<Block>, Error> {
        if let Err(e) = ptr.check(&self.fs.volume(), kind, level) {
            self.error(corrupt(ptr.block, object)(e));
            return Ok(None);
        }
        if !self.mark(ptr.block, 1, object)? {
            return Ok(None);
        }
        self.read(ptr, kind, level, object)
    }

    /// Relit un bloc déjà marqué (second passage).
    fn read(
        &mut self,
        ptr: &Pointer,
        kind: BlockKind,
        level: u8,
        object: u64,
    ) -> Result<Option<Block>, Error> {
        match self
            .fs
            .read_meta(ptr, kind, level, object, &mut self.budget)
        {
            Ok(b) => Ok(Some(b)),
            Err(Error::WorkLimit) => Err(Error::WorkLimit),
            Err(e) => {
                self.error(e);
                Ok(None)
            }
        }
    }

    /// Note une erreur non fatale ; propage `WorkLimit` et `MemoryLimit`.
    fn soft(&mut self, r: Result<(), Error>) -> Result<(), Error> {
        match r {
            Ok(()) => Ok(()),
            Err(e @ (Error::WorkLimit | Error::MemoryLimit)) => Err(e),
            Err(e) => {
                self.error(e);
                Ok(())
            }
        }
    }
}

/// Vérifie tout le volume monté.
pub fn check<D: BlockDevice>(fs: &Filesystem<D>, limits: &CheckLimits) -> CheckReport {
    let sb = *fs.superblock();
    let derived = sb.total_blocks.saturating_mul(2).saturating_add(4096);
    let mut c = Ctx {
        fs,
        budget: Budget::new(limits.max_blocks_read.min(derived)),
        limits: *limits,
        memory: 0,
        report: CheckReport::default(),
        visited: BTreeMap::new(),
        objects: Vec::new(),
        dirs: Vec::new(),
        domains: None,
        key_version: None,
    };
    if let Err(e) = run(&mut c) {
        c.error(e);
    }
    c.report.used_blocks = visited_count(&c.visited);
    c.report.blocks_read = c.budget.used();
    c.report.memory = c.memory;
    c.report
}

fn run<D: BlockDevice>(c: &mut Ctx<'_, D>) -> Result<(), Error> {
    let sb = *c.fs.superblock();
    for p in positions(sb.total_blocks) {
        c.set_visited(p)?;
    }
    object_table(c)?;
    for required in [OBJ_DOMAINS, OBJ_ROOT] {
        if find(&c.objects, required).is_none() {
            c.error(corrupt(0, required)(FormatError::MissingObject));
        }
    }
    keys_agree(c);
    let dirs = core::mem::take(&mut c.dirs);
    for d in &dirs {
        directory(c, d)?;
    }
    reachability(c);
    domain_usage(c);
    space_map(c)
}

fn find(objects: &[Rec], id: u64) -> Option<usize> {
    objects.binary_search_by_key(&id, |r| r.id).ok()
}

/// Table des objets : chaque bloc de radix à sa position, chaque objet
/// vérifié dans l'ordre croissant des identifiants.
fn object_table<D: BlockDevice>(c: &mut Ctx<'_, D>) -> Result<(), Error> {
    let sb = *c.fs.superblock();
    let root = sb.object_table;
    let mut stack: Vec<(Pointer, u64)> = alloc::vec![(root, 0)];
    while let Some((ptr, base)) = stack.pop() {
        let Some(b) = c.meta(&ptr, BlockKind::ObjectTable, ptr.level, 0)? else {
            continue;
        };
        if let Err(e) = check_radix(&b, &ptr, base) {
            c.error(corrupt(ptr.block, 0)(e));
            continue;
        }
        let unit = radix_capacity(ptr.level);
        if ptr.level > 0 {
            // Enfants empilés en ordre décroissant : dépilés en ordre
            // croissant.
            for i in (0..RADIX_FANOUT).rev() {
                if let Ok(Some(child)) = radix_entry(&b, i) {
                    stack.push((child, base.saturating_add(i.saturating_mul(unit))));
                }
            }
        } else {
            // Feuille : objets en ordre croissant (les fiches restent triées).
            for i in 0..RADIX_FANOUT {
                if let Ok(Some(child)) = radix_entry(&b, i) {
                    stack_object(c, base.saturating_add(i), &child)?;
                }
            }
        }
    }
    c.report.objects = c.objects.len() as u64;
    Ok(())
}

/// Un objet désigné par la feuille du radix : identifiant, nœud, contenu.
fn stack_object<D: BlockDevice>(c: &mut Ctx<'_, D>, id: u64, ptr: &Pointer) -> Result<(), Error> {
    let sb = *c.fs.superblock();
    let keys = id == OBJ_KEYS && sb.encrypted();
    if id == 0 || (id > OBJ_ROOT && id < FIRST_USER_OBJECT && !keys) || id >= sb.next_object {
        c.error(corrupt(ptr.block, id)(FormatError::BadObjectId));
        return Ok(());
    }
    if let Err(e) = ptr.check(&c.fs.volume(), BlockKind::ObjectNode, 0) {
        c.error(corrupt(ptr.block, id)(e));
        return Ok(());
    }
    if !c.mark(ptr.block, 1, id)? {
        return Ok(());
    }
    let node = match c.fs.node_at(ptr, id, &mut c.budget) {
        Ok(n) => n,
        Err(Error::WorkLimit) => return Err(Error::WorkLimit),
        Err(e) => {
            c.error(e);
            return Ok(());
        }
    };
    c.push_object(Rec {
        id,
        parent: node.parent,
        kind: node.kind,
        domain: node.domain,
        sealed: node.object_nonce.is_some(),
        referenced: false,
        state: 0,
    })?;
    if id == OBJ_DOMAINS {
        let r = file(c, &node);
        c.soft(r)?;
        let r = domain_table(c, &node);
        c.soft(r)?;
    } else if id == OBJ_KEYS {
        let r = file(c, &node);
        c.soft(r)?;
        let r = key_table(c, &node);
        c.soft(r)?;
    } else if node.kind == ObjectKind::Directory {
        c.report.directories = c.report.directories.saturating_add(1);
        c.push_dir(DirRec { id, node: *ptr })?;
    } else {
        c.report.files = c.report.files.saturating_add(1);
        c.report.bytes = c.report.bytes.saturating_add(node.size);
        let r = file(c, &node);
        c.soft(r)?;
    }
    count_domain(c, &node);
    cipher_agrees(c, &node);
    dates_agree(c, &node);
    Ok(())
}

/// Un nœud n'est daté que sur un volume qui porte la fonction des dates.
fn dates_agree<D: BlockDevice>(c: &mut Ctx<'_, D>, node: &ObjectNode) {
    if node.dated && !c.fs.superblock().dated() {
        c.error(corrupt(0, node.id)(FormatError::DatesWithoutFeature));
    }
}

/// Un fichier est chiffré si et seulement si son domaine chiffre (le
/// domaine système jamais) ; un dossier n'a de noms chiffrés (0.21.0) que
/// dans un domaine qui chiffre, et peut y garder des noms clairs (dossier
/// d'avant 0.21.0, ou rangé plein dans le domaine).
fn cipher_agrees<D: BlockDevice>(c: &mut Ctx<'_, D>, node: &ObjectNode) {
    let Some(list) = c.domains.as_ref() else {
        return;
    };
    let domain = usize::try_from(node.domain)
        .ok()
        .and_then(|i| list.get(i))
        .is_some_and(|d| d.key_version.is_some());
    let file = node.kind == ObjectKind::File && node.id >= FIRST_USER_OBJECT;
    let sealed = node.object_nonce.is_some();
    let bad = if file {
        sealed != domain
    } else {
        sealed && !domain
    };
    if bad {
        c.error(corrupt(0, node.id)(FormatError::CipherMismatch));
    }
}

/// Table des clés (objet 4) : forme, paramètres d'Argon2id dans les bornes
/// d'Onyx, sans clé (rien ne s'ouvre ici).
fn key_table<D: BlockDevice>(c: &mut Ctx<'_, D>, node: &ObjectNode) -> Result<(), Error> {
    let bad = corrupt(0, OBJ_KEYS);
    let NodeContent::Inline(data) = &node.content else {
        return Err(bad(FormatError::BadKeyTable));
    };
    let table = KeyTable::decode(data).map_err(&bad)?;
    for slot in table.slots.iter().flatten() {
        if let SlotKind::Passphrase { m_kib, t, p } = slot.kind
            && KdfParams::new(m_kib, t, p).is_err()
        {
            return Err(bad(FormatError::BadKeyTable));
        }
    }
    c.key_version = Some(table.version());
    Ok(())
}

/// Les domaines chiffrés ne vivent que sur un volume qui chiffre, sous la
/// version de sa table des clés ; la table est là si et seulement si le
/// volume le dit.
fn keys_agree<D: BlockDevice>(c: &mut Ctx<'_, D>) {
    let sb = *c.fs.superblock();
    if sb.encrypted() && c.key_version.is_none() {
        c.error(corrupt(0, OBJ_KEYS)(FormatError::MissingObject));
    }
    let table = c.key_version.flatten();
    let stray = c.domains.as_ref().is_some_and(|list| {
        list.iter()
            .any(|d| d.key_version.is_some() && d.key_version != table)
    });
    if stray {
        c.error(corrupt(0, OBJ_DOMAINS)(FormatError::CipherMismatch));
    }
}

/// Ajoute les blocs comptés d'un objet à son domaine.
fn count_domain<D: BlockDevice>(c: &mut Ctx<'_, D>, node: &ObjectNode) {
    let Some(list) = c.domains.as_mut() else {
        return;
    };
    match usize::try_from(node.domain)
        .ok()
        .and_then(|i| list.get_mut(i))
    {
        Some(d) => {
            d.counted = d.counted.saturating_add(node.blocks);
            // Le domaine système ne compte pas ses objets.
            if node.domain != 0 {
                d.counted_objects = d.counted_objects.saturating_add(1);
            }
        }
        None => c.error(corrupt(0, node.id)(FormatError::UnknownDomain)),
    }
}

/// Fichier ou table des domaines : étendues en flux (ordre, taille,
/// partage vu avant toute lecture), sommes relues, blocs comptés.
fn file<D: BlockDevice>(c: &mut Ctx<'_, D>, node: &ObjectNode) -> Result<(), Error> {
    let id = node.id;
    let limit = blocks_for(node.size);
    let mut s = Stream {
        blocks: 1,
        end: 0,
        limit,
        sealed: node.object_nonce.is_some(),
    };
    match &node.content {
        NodeContent::Extents(list) => {
            for e in list {
                extent(c, &mut s, e, id)?;
            }
        }
        NodeContent::ExtentTree(root) => extent_tree(c, &mut s, root, id)?,
        NodeContent::Inline(_) | NodeContent::Directory(_) => {}
    }
    if s.blocks != node.blocks {
        c.error(corrupt(0, id)(FormatError::UsageMismatch));
    }
    Ok(())
}

/// État du flux des étendues d'un fichier.
struct Stream {
    /// Blocs comptés jusqu'ici (nœud compris).
    blocks: u64,
    /// Fin logique de l'étendue précédente.
    end: u64,
    /// Blocs logiques du fichier.
    limit: u64,
    /// Le fichier est chiffré : chacune de ses étendues est scellée.
    sealed: bool,
}

/// Une étendue : ordre, bornes, partage, lecture et somme.
fn extent<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    s: &mut Stream,
    e: &Extent,
    id: u64,
) -> Result<(), Error> {
    if u64::from(e.logical) < s.end {
        return Err(corrupt(0, id)(FormatError::ExtentsOverlap));
    }
    if e.seal.is_some() != s.sealed {
        return Err(corrupt(e.physical, id)(FormatError::CipherMismatch));
    }
    s.end = e.logical_end();
    if s.end > s.limit {
        return Err(corrupt(0, id)(FormatError::ExtentBeyondSize));
    }
    s.blocks = s.blocks.saturating_add(u64::from(e.length));
    if let Err(err) = e.check(&c.fs.volume()) {
        c.error(corrupt(e.physical, id)(err));
        return Ok(());
    }
    if !c.mark(e.physical, u64::from(e.length), id)? {
        return Ok(());
    }
    match c.fs.read_raw_extent(e, id, &mut c.budget) {
        Ok(_) => Ok(()),
        Err(Error::WorkLimit) => Err(Error::WorkLimit),
        Err(err) => {
            c.error(err);
            Ok(())
        }
    }
}

/// Arbre d'étendues en profondeur, dans l'ordre des clés ; chaque nœud reçoit
/// ses bornes `[basse, haute)` et, sauf la racine, doit commencer à sa clé.
fn extent_tree<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    s: &mut Stream,
    root: &Pointer,
    id: u64,
) -> Result<(), Error> {
    let mut stack: Vec<(Pointer, u64, Option<u64>, bool)> = alloc::vec![(*root, 0, None, false)];
    while let Some((ptr, lower, upper, exact)) = stack.pop() {
        let Some(b) = c.meta(&ptr, BlockKind::ExtentTree, ptr.level, id)? else {
            continue;
        };
        s.blocks = s.blocks.saturating_add(1);
        let bad = corrupt(ptr.block, id);
        let (h, en) = ExtentNode::decode(&b).map_err(&bad)?;
        h.check(&ptr, id).map_err(&bad)?;
        match en {
            ExtentNode::Inner(list) => {
                let keys: Vec<u64> = list.iter().map(|(k, _)| u64::from(*k)).collect();
                check_bounds(&keys, &lower, upper.as_ref(), exact).map_err(&bad)?;
                for (i, (key, child)) in list.into_iter().enumerate().rev() {
                    let next = keys.get(i.saturating_add(1)).copied().or(upper);
                    stack.push((child, u64::from(key), next, true));
                }
            }
            ExtentNode::Leaf(list) => {
                let keys: Vec<u64> = list.iter().map(|e| u64::from(e.logical)).collect();
                check_bounds(&keys, &lower, upper.as_ref(), exact).map_err(&bad)?;
                let hi = upper.unwrap_or(u64::MAX);
                if list.iter().any(|e| e.logical_end() > hi) {
                    return Err(bad(FormatError::ExtentBeyondSize));
                }
                for e in &list {
                    extent(c, s, e, id)?;
                }
            }
        }
    }
    Ok(())
}

/// Table des domaines : lue par étendues de 64 Kio, chaque enregistrement
/// décodé et gardé en 16 octets.
fn domain_table<D: BlockDevice>(c: &mut Ctx<'_, D>, node: &ObjectNode) -> Result<(), Error> {
    let bad = corrupt(0, OBJ_DOMAINS);
    let max = MAX_DOMAINS.saturating_mul(DOMAIN_SIZE as u64);
    if node.size > max {
        return Err(bad(FormatError::BadSize));
    }
    let mut list: Vec<DomRec> = Vec::new();
    let mut buf = alloc::vec![0u8; 16 * BLOCK_SIZE];
    let mut offset = 0u64;
    while offset < node.size {
        let n = c.fs.read_content(node, offset, &mut buf, &mut c.budget)?;
        let chunk = buf.get(..n).unwrap_or(&[]);
        for rec in chunk.chunks_exact(DOMAIN_SIZE) {
            let mut a = [0u8; DOMAIN_SIZE];
            a.copy_from_slice(rec);
            let d = Domain::decode(&a).map_err(&bad)?;
            check_domain(list.len(), &d).map_err(&bad)?;
            let more = c.room::<DomRec>(list.len(), list.capacity())?;
            list.reserve_exact(more);
            list.push(DomRec {
                declared: d.usage,
                counted: 0,
                declared_objects: d.objects,
                counted_objects: 0,
                key_version: d.encrypted().then_some(d.key_version),
            });
        }
        if n == 0 {
            return Err(bad(FormatError::Truncated));
        }
        offset = offset.saturating_add(n as u64);
    }
    c.domains = Some(list);
    Ok(())
}

/// Un dossier : arbre parcouru en flux, chaque entrée confrontée à la fiche
/// de l'objet qu'elle désigne ; compte coupé à la taille annoncée + 1.
fn directory<D: BlockDevice>(c: &mut Ctx<'_, D>, d: &DirRec) -> Result<(), Error> {
    let id = d.id;
    // Le nœud a déjà été vérifié ; on le relit au lieu de le garder.
    let node = match c.fs.node_at(&d.node, id, &mut c.budget) {
        Ok(n) => n,
        Err(Error::WorkLimit) => return Err(Error::WorkLimit),
        Err(e) => {
            c.error(e);
            return Ok(());
        }
    };
    let NodeContent::Directory(root) = node.content else {
        return Ok(());
    };
    let sealed = node.object_nonce.is_some();
    let mut blocks = 1u64;
    let mut count = 0u64;
    if let Some(root) = root {
        let at = (id, sealed.then_some(node.domain));
        let r = dir_tree(c, (&root, sealed), at, node.size, &mut count, &mut blocks);
        c.soft(r)?;
    }
    if count != node.size {
        c.error(corrupt(0, id)(FormatError::EntryCountMismatch));
    }
    if blocks != node.blocks {
        c.error(corrupt(0, id)(FormatError::UsageMismatch));
    }
    Ok(())
}

/// Nœud de dossier à visiter : pointeur, bornes basse et haute, clé exacte.
type DirTask = (Pointer, Vec<u8>, Option<Vec<u8>>, bool);

/// Sans clé, un nom chiffré ne se vérifie qu'en forme (`sealed`) : longueur
/// d'un nom chiffré ; un nom clair, en entier.
fn dir_tree<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    (root, sealed): (&Pointer, bool),
    at: (u64, Option<u32>),
    size: u64,
    count: &mut u64,
    blocks: &mut u64,
) -> Result<(), Error> {
    let id = at.0;
    let mut stack: Vec<DirTask> = alloc::vec![(*root, Vec::new(), None, false)];
    while let Some((ptr, lower, upper, exact)) = stack.pop() {
        let Some(b) = c.meta(&ptr, BlockKind::DirTree, ptr.level, id)? else {
            continue;
        };
        *blocks = blocks.saturating_add(1);
        let bad = corrupt(ptr.block, id);
        let (h, dn) = DirNode::decode(&b).map_err(&bad)?;
        h.check(&ptr, id).map_err(&bad)?;
        match dn {
            DirNode::Inner(list) => {
                let keys: Vec<&[u8]> = list.iter().map(|(k, _)| k.as_slice()).collect();
                check_bounds(&keys, lower.as_slice(), upper.as_deref(), exact).map_err(&bad)?;
                let nexts: Vec<Option<Vec<u8>>> = (0..list.len())
                    .map(|i| {
                        keys.get(i.saturating_add(1))
                            .map(|k| k.to_vec())
                            .or_else(|| upper.clone())
                    })
                    .collect();
                for ((key, child), next) in list.into_iter().zip(nexts).rev() {
                    stack.push((child, key, next, true));
                }
            }
            DirNode::Leaf(list) => {
                let keys: Vec<&[u8]> = list.iter().map(|e| e.name.as_slice()).collect();
                check_bounds(&keys, lower.as_slice(), upper.as_deref(), exact).map_err(&bad)?;
                for e in &list {
                    validate_stored_name(&e.name, sealed).map_err(&bad)?;
                    *count = count.saturating_add(1);
                    if *count > size {
                        // Plus d'entrées que la taille annoncée : on s'arrête
                        // là (l'erreur de compte suit).
                        return Ok(());
                    }
                    edge(c, at, e.object, e.kind);
                }
            }
        }
    }
    Ok(())
}

/// Entrée `dir → object` : l'objet existe, a le genre annoncé, `dir` pour
/// parent, et n'est désigné qu'une fois. Sous un dossier aux noms scellés
/// (`sealed` : son domaine), il est du même domaine et scellé lui aussi
/// (0.21.7, la règle de l'exécution : `fs::vouch`).
fn edge<D: BlockDevice>(
    c: &mut Ctx<'_, D>,
    (dir, sealed): (u64, Option<u32>),
    object: u64,
    kind: ObjectKind,
) {
    let Some(i) = find(&c.objects, object) else {
        return c.error(corrupt(0, object)(FormatError::MissingObject));
    };
    let Some(r) = c.objects.get_mut(i) else {
        return;
    };
    let err = if r.referenced {
        Some(FormatError::OrphanObject)
    } else if r.kind != kind {
        Some(FormatError::BadObjectKind)
    } else if r.parent != dir {
        Some(FormatError::BadParent)
    } else if sealed.is_some_and(|domain| r.domain != domain || !r.sealed) {
        r.referenced = true;
        Some(FormatError::CipherMismatch)
    } else {
        r.referenced = true;
        None
    };
    if let Some(e) = err {
        c.error(corrupt(0, object)(e));
    }
}

/// Chaque objet ordinaire est atteint depuis la racine : désigné, et ses
/// parents le sont jusqu'à la racine, sans cycle. Remontée des parents en
/// deux passes (marquer « en cours », puis propager le verdict) : chaque
/// fiche reçoit son verdict une fois, sans pile.
fn reachability<D: BlockDevice>(c: &mut Ctx<'_, D>) {
    const UNKNOWN: u8 = 0;
    const WALKING: u8 = 1;
    const GOOD: u8 = 2;
    const BAD: u8 = 3;
    for start in 0..c.objects.len() {
        // Passe 1 : remonter jusqu'à un verdict ; la fiche qui le décide le
        // reçoit aussitôt, les autres sont « en cours ».
        let mut i = start;
        let verdict = loop {
            let Some(r) = c.objects.get(i).copied() else {
                break BAD;
            };
            match r.state {
                GOOD => break GOOD,
                BAD | WALKING => break BAD,
                _ => {}
            }
            let terminal = if r.id == OBJ_ROOT {
                Some(GOOD)
            } else if r.id < FIRST_USER_OBJECT {
                // Table des domaines : hors de l'arbre, sans verdict utile.
                Some(GOOD)
            } else if !r.referenced {
                Some(BAD)
            } else {
                None
            };
            if let Some(v) = terminal {
                set_state(c, i, v);
                break v;
            }
            if let Some(x) = c.objects.get_mut(i) {
                x.state = WALKING;
            }
            match find(&c.objects, r.parent) {
                Some(p) => i = p,
                None => break BAD,
            }
        };
        // Passe 2 : propager le verdict le long du même chemin.
        let mut i = start;
        while c.objects.get(i).is_some_and(|x| x.state == WALKING) {
            set_state(c, i, verdict);
            match c.objects.get(i).and_then(|x| find(&c.objects, x.parent)) {
                Some(p) => i = p,
                None => break,
            }
        }
        debug_assert!(c.objects.get(start).is_none_or(|x| x.state != UNKNOWN));
    }
}

/// Donne son verdict à la fiche `i` ; un objet ordinaire non atteint est
/// orphelin.
fn set_state<D: BlockDevice>(c: &mut Ctx<'_, D>, i: usize, verdict: u8) {
    let Some(x) = c.objects.get_mut(i) else {
        return;
    };
    x.state = verdict;
    let id = x.id;
    if verdict == 3 && id >= FIRST_USER_OBJECT {
        c.error(corrupt(0, id)(FormatError::OrphanObject));
    }
}

/// Usage de chaque domaine : la somme des blocs comptés de ses objets ; et,
/// sur un volume qui le dit ([`RO_COMPAT_OBJECT_COUNTS`]), le nombre de ses
/// objets.
fn domain_usage<D: BlockDevice>(c: &mut Ctx<'_, D>) {
    let Some(list) = c.domains.take() else {
        return;
    };
    let objects = c.fs.superblock().ro_compat & RO_COMPAT_OBJECT_COUNTS != 0;
    if list
        .iter()
        .any(|d| d.declared != d.counted || (objects && d.declared_objects != d.counted_objects))
    {
        c.error(corrupt(0, OBJ_DOMAINS)(FormatError::UsageMismatch));
    }
}

/// Carte d'espace : premier passage pour marquer ses propres blocs (radix
/// lus, feuilles marquées sans être lues), second pour comparer chaque
/// feuille aux blocs atteints, fenêtre par fenêtre.
fn space_map<D: BlockDevice>(c: &mut Ctx<'_, D>) -> Result<(), Error> {
    let sb = *c.fs.superblock();
    let leaves = sb.total_blocks.div_ceil(BITMAP_BITS);
    let mut stack: Vec<(Pointer, u64)> = alloc::vec![(sb.space_map, 0)];
    // Premier passage : chaque bloc de la carte compté une fois. À la
    // première faute, la carte est fautive : la comparer ne dirait rien de
    // plus, et une faute par entrée inonderait le rapport.
    while let Some((ptr, base)) = stack.pop() {
        let Some(b) = c.meta(&ptr, BlockKind::SpaceMap, ptr.level, 0)? else {
            return Ok(());
        };
        if let Err(e) = check_radix(&b, &ptr, base) {
            c.error(corrupt(ptr.block, 0)(e));
            return Ok(());
        }
        let unit = radix_capacity(ptr.level);
        for i in (0..RADIX_FANOUT).rev() {
            let Ok(Some(child)) = radix_entry(&b, i) else {
                continue;
            };
            let index = base.saturating_add(i.saturating_mul(unit));
            if ptr.level > 0 {
                stack.push((child, index));
            } else if index >= leaves {
                c.error(corrupt(ptr.block, 0)(FormatError::SpaceMapMismatch));
                return Ok(());
            } else if let Err(e) = child.check(&c.fs.volume(), BlockKind::Bitmap, 0) {
                c.error(corrupt(ptr.block, 0)(e));
                return Ok(());
            } else if !c.mark(child.block, 1, 0)? {
                return Ok(());
            }
        }
    }
    // Second passage : feuilles dans l'ordre, comparées aux blocs atteints.
    let mut next_leaf = 0u64;
    let mut stack: Vec<(Pointer, u64)> = alloc::vec![(sb.space_map, 0)];
    while let Some((ptr, base)) = stack.pop() {
        let Some(b) = c.read(&ptr, BlockKind::SpaceMap, ptr.level, 0)? else {
            return Ok(());
        };
        // Relu : le périphérique pourrait rendre autre chose (M2).
        if let Err(e) = check_radix(&b, &ptr, base) {
            c.error(corrupt(ptr.block, 0)(e));
            return Ok(());
        }
        let unit = radix_capacity(ptr.level);
        if ptr.level > 0 {
            for i in (0..RADIX_FANOUT).rev() {
                if let Ok(Some(child)) = radix_entry(&b, i) {
                    stack.push((child, base.saturating_add(i.saturating_mul(unit))));
                }
            }
            continue;
        }
        // Feuilles en ordre croissant.
        for i in 0..RADIX_FANOUT {
            let Ok(Some(child)) = radix_entry(&b, i) else {
                continue;
            };
            let index = base.saturating_add(i);
            // Feuilles absentes avant celle-ci : « tous libres ».
            if let Some(first) = gap_first_set(c, next_leaf, index) {
                c.error(corrupt(first, 0)(FormatError::SpaceMapMismatch));
                return Ok(());
            }
            let Some(leaf) = c.read(&child, BlockKind::Bitmap, 0, 0)? else {
                return Ok(());
            };
            if let Err(e) = check_bitmap(&leaf, &child, index) {
                c.error(corrupt(child.block, 0)(e));
                return Ok(());
            }
            if let Some(first) = window_first_set(c, index, Some(&leaf)) {
                c.error(corrupt(first, 0)(FormatError::SpaceMapMismatch));
                return Ok(());
            }
            next_leaf = index.saturating_add(1);
        }
    }
    if let Some(first) = gap_first_set(c, next_leaf, leaves) {
        c.error(corrupt(first, 0)(FormatError::SpaceMapMismatch));
        return Ok(());
    }
    // Chaque feuille égale sa fenêtre, aucune fenêtre sans feuille n'a de bloc
    // atteint : les blocs alloués sont exactement les blocs atteints.
    if visited_count(&c.visited) != sb.used_blocks {
        c.error(corrupt(0, 0)(FormatError::SpaceMapMismatch));
    }
    Ok(())
}

/// Fenêtre, octet et masque du bloc `b` dans la carte des blocs atteints.
fn place(b: u64) -> (u64, usize, u8) {
    let w = b / BITMAP_BITS;
    let bit = b % BITMAP_BITS;
    // `bit` < 32 512 : l'octet tient dans une fenêtre.
    let byte = usize::try_from(bit / 8).unwrap_or(WINDOW);
    (w, byte, 1u8 << (bit % 8))
}

/// Blocs atteints.
fn visited_count(v: &BTreeMap<u64, Box<[u8; WINDOW]>>) -> u64 {
    v.values()
        .flat_map(|w| w.iter())
        .map(|b| u64::from(b.count_ones()))
        .sum()
}

/// Premier bloc atteint dans les fenêtres `[from, to)`, que la carte dit
/// « tous libres » (feuilles absentes) : seules les fenêtres créées sont
/// regardées.
fn gap_first_set<D: BlockDevice>(c: &Ctx<'_, D>, from: u64, to: u64) -> Option<u64> {
    if from >= to {
        return None;
    }
    c.visited
        .range(from..to)
        .find_map(|(&f, _)| window_first_set(c, f, None))
}

/// Premier bloc de la fenêtre de la feuille `f` où la carte (`leaf`, ou
/// « tous libres ») diffère des blocs atteints.
fn window_first_set<D: BlockDevice>(c: &Ctx<'_, D>, f: u64, leaf: Option<&Block>) -> Option<u64> {
    let seen = c.visited.get(&f);
    if seen.is_none() && leaf.is_none() {
        return None;
    }
    let header = ardoise_format::HEADER_SIZE;
    for j in 0..WINDOW {
        let s = seen.and_then(|w| w.get(j)).copied().unwrap_or(0);
        let want = leaf
            .and_then(|l| l.get(header.saturating_add(j)))
            .copied()
            .unwrap_or(0);
        if s != want {
            let bit = (s ^ want).trailing_zeros();
            return Some(
                f.saturating_mul(BITMAP_BITS)
                    .saturating_add((j as u64).saturating_mul(8))
                    .saturating_add(u64::from(bit)),
            );
        }
    }
    None
}
