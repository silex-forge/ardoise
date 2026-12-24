//! Volume monté : choix du superbloc et lecture vérifiée.
//!
//! Chaque bloc lu débite le budget de l'opération, puis est vérifié contre
//! le pointeur qui le désigne (somme, genre, niveau, naissance) et contre
//! son en-tête. Toute descente (radix, arbres B+) suit un niveau qui décroît
//! strictement : aucune image ne peut la faire boucler.

use alloc::vec;
use alloc::vec::Vec;

use ardoise_format::crc32c::crc32c;
use ardoise_format::{
    BLOCK_SIZE, BLOCK_SIZE_U64, Block, BlockKind, DOMAIN_SIZE, DirEntry, DirNode, Domain, Extent,
    ExtentNode, FIRST_USER_OBJECT, FormatError, MAX_DOMAINS, MIN_VOLUME_BLOCKS, NodeContent,
    NodeHeader, OBJ_DOMAINS, OBJ_ROOT, ObjectKind, ObjectNode, Pointer, RADIX_FANOUT, Superblock,
    Volume, blocks_for, check_bitmap, check_radix, radix_capacity, radix_digit, radix_entry,
    validate_domains, validate_name,
};

use crate::crypt::Keyring;
use crate::{BlockDevice, Budget, Error};

/// Une copie lue du superbloc : son état, et son contenu s'il est valide.
type ReadCopy = (CopyState, Option<Superblock>);
/// Plus long chemin accepté par [`Filesystem::resolve`], en octets.
pub const MAX_PATH_LEN: usize = 4096;
/// Plus d'entrées rendues par un appel à [`Filesystem::list`].
pub const MAX_LIST: usize = 1024;

/// État d'une copie du superbloc au montage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyState {
    /// Bloc entièrement nul (copie jamais écrite).
    Empty,
    /// Copie valide, de cette génération.
    Valid(u64),
    /// Copie refusée.
    Invalid(FormatError),
    /// Lecture impossible.
    Io,
}

/// Ce que le montage a constaté sur les quatre copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountReport {
    /// Copies aux blocs 0, 1, N − 2, N − 1 (N : taille du volume monté).
    pub copies: [CopyState; 4],
    /// Un primaire et son miroir valides mais différents.
    pub disagreement: bool,
}

impl MountReport {
    /// Volume dégradé, à réparer par `scrub` : une copie refusée ou
    /// illisible, ou un primaire et son miroir qui ne disent pas la même
    /// chose (contenus différents, génération différente, l'un écrit et
    /// l'autre vide).
    #[must_use]
    pub fn degraded(&self) -> bool {
        let [p0, p1, m0, m1] = self.copies;
        let broken = |c: CopyState| matches!(c, CopyState::Invalid(_) | CopyState::Io);
        self.disagreement || self.copies.into_iter().any(broken) || p0 != m0 || p1 != m1
    }
}

/// Métadonnées d'un objet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    /// Identifiant.
    pub id: u64,
    /// Genre.
    pub kind: ObjectKind,
    /// Octets (fichier) ou entrées (dossier).
    pub size: u64,
    /// Création (ns UTC depuis 1970) ; `None` : inconnue (écrite sans
    /// heure, ou volume d'avant 0.20.0).
    pub created: Option<u64>,
    /// Dernière modification, de même.
    pub modified: Option<u64>,
    /// Dossier parent.
    pub parent: u64,
    /// Domaine de quota.
    pub domain: u32,
    /// Blocs comptés.
    pub blocks: u64,
}

/// Volume Ardoise monté en lecture.
#[derive(Debug)]
pub struct Filesystem<D> {
    pub(crate) dev: D,
    pub(crate) sb: Superblock,
    pub(crate) report: MountReport,
    /// Clés du volume, après `unlock` (0.19.0).
    pub(crate) keys: Option<Keyring>,
}

/// Fabrique l'erreur `Corrupted` d'un bloc et d'un objet.
pub(crate) fn corrupt(block: u64, object: u64) -> impl Fn(FormatError) -> Error {
    move |reason| Error::Corrupted {
        block,
        object,
        reason,
    }
}

/// Objets visibles par l'interface publique : la racine et les objets
/// ordinaires.
pub(crate) fn public_id(id: u64) -> Result<(), Error> {
    if id == OBJ_ROOT || id >= FIRST_USER_OBJECT {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

/// Ce qu'une entrée de dossier doit retrouver dans le nœud de l'objet
/// qu'elle désigne (0.21.7, audit du 2026-12-24) : son genre, son parent,
/// son domaine, et s'il est scellé (nonce d'objet posé).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seat {
    pub(crate) kind: ObjectKind,
    pub(crate) parent: u64,
    pub(crate) domain: u32,
    pub(crate) sealed: bool,
}

impl Seat {
    pub(crate) const fn of(node: &ObjectNode) -> Self {
        Self {
            kind: node.kind,
            parent: node.parent,
            domain: node.domain,
            sealed: node.object_nonce.is_some(),
        }
    }
}

/// L'entrée `entry` du dossier `dir` (de place `at`) désigne-t-elle bien
/// l'objet de place `child` ?
///
/// - Le genre est celui de l'entrée, et le parent est ce dossier : un objet
///   n'a qu'un parent, donc ce qu'on atteint depuis la racine est un arbre
///   — ni cycle ni objet à deux noms ne se parcourt (constat A3).
/// - Sous un dossier aux noms scellés, l'objet est du même domaine et
///   scellé lui aussi (constat A1). Les noms scellés ne se forgent pas sans
///   la clé, mais le nœud de l'enfant n'est gardé que par des sommes :
///   sans cette règle, qui écrit le disque éteint retire le nonce d'un
///   fichier (contenu de son choix, lu sans refus, puis réécrit en clair),
///   le range au domaine système, ou rend clairs les noms d'un
///   sous-dossier. L'interface ne fabrique jamais cet état : un fichier ne
///   change pas de domaine chiffré, un dossier créé sous des noms scellés
///   naît scellé, et ni [`crate::FsWriter::move_to_domain`] ni
///   [`crate::FsWriter::rename`] n'y font entrer autre chose.
pub(crate) fn vouch(dir: u64, at: Seat, entry: &DirEntry, child: Seat) -> Result<(), Error> {
    let bad = corrupt(0, entry.object);
    if child.kind != entry.kind {
        return Err(bad(FormatError::BadObjectKind));
    }
    if child.parent != dir {
        return Err(bad(FormatError::BadParent));
    }
    if at.sealed && (child.domain != at.domain || !child.sealed) {
        return Err(bad(FormatError::CipherMismatch));
    }
    Ok(())
}

/// Une entrée qui désigne un objet absent de la table : corruption, pas
/// « introuvable » (le nom, lui, existe).
pub(crate) fn missing(object: u64) -> impl Fn(Error) -> Error {
    move |e| match e {
        Error::NotFound => corrupt(0, object)(FormatError::MissingObject),
        other => other,
    }
}

impl<D: BlockDevice> Filesystem<D> {
    /// Monte le volume : lit les primaires (blocs 0 et 1), puis les miroirs
    /// aux deux derniers blocs du volume que chaque primaire valide annonce
    /// (ou de la partition si aucun ne l'est), et garde la génération la plus
    /// haute parmi les copies valides (à égalité, le primaire). Une copie
    /// d'une autre version ou à fonction incompatible inconnue fait refuser
    /// tout le volume ([`Error::Unsupported`]).
    pub fn mount(dev: D) -> Result<Self, Error> {
        let (sb, report) = Self::find(&dev)?;
        Ok(Self {
            dev,
            sb,
            keys: None,
            report,
        })
    }

    /// Le superbloc à monter sur `dev`, et ce qu'en disent les copies.
    pub(crate) fn find(dev: &D) -> Result<(Superblock, MountReport), Error> {
        let n = dev.block_count();
        if n < MIN_VOLUME_BLOCKS {
            return Err(Error::NoValidSuperblock);
        }
        let read = |pos: u64| -> (CopyState, Option<Superblock>) {
            let mut b = [0u8; BLOCK_SIZE];
            if dev.read_block(pos, &mut b).is_err() {
                (CopyState::Io, None)
            } else if b.iter().all(|&x| x == 0) {
                (CopyState::Empty, None)
            } else {
                match Superblock::decode(&b, pos, n) {
                    Ok(s) => (CopyState::Valid(s.generation), Some(s)),
                    Err(e) => (CopyState::Invalid(e), None),
                }
            }
        };
        let primaries = [read(0), read(1)];
        // Au plus deux tailles annoncées (un agrandissement en cours), sinon
        // celle de la partition.
        let mut totals: Vec<u64> = primaries
            .iter()
            .filter_map(|(_, s)| s.map(|s| s.total_blocks))
            .collect();
        totals.dedup();
        if totals.is_empty() {
            totals.push(n);
        }
        let mirrors: Vec<(u64, [ReadCopy; 2])> = totals
            .iter()
            .map(|&t| (t, [read(t.saturating_sub(2)), read(t.saturating_sub(1))]))
            .collect();
        let all = primaries
            .iter()
            .chain(mirrors.iter().flat_map(|(_, m)| m.iter()));
        let mut best: Option<Superblock> = None;
        for (state, s) in all {
            if matches!(
                state,
                CopyState::Invalid(FormatError::BadVersion | FormatError::UnknownFeatures)
            ) {
                return Err(Error::Unsupported);
            }
            // Primaires d'abord : à génération égale, le primaire reste.
            if let Some(s) = s
                && best.is_none_or(|cur| s.generation > cur.generation)
            {
                best = Some(*s);
            }
        }
        let sb = best.ok_or(Error::NoValidSuperblock)?;
        let [(p0, d0), (p1, d1)] = primaries;
        let [(m0, e0), (m1, e1)] = mirrors
            .iter()
            .find(|(t, _)| *t == sb.total_blocks)
            .map_or([(CopyState::Empty, None); 2], |(_, m)| *m);
        // Primaire et miroir ne diffèrent que par l'octet de copie (et
        // donc la somme) : on compare leurs contenus décodés.
        let differ = |a: Option<Superblock>, b: Option<Superblock>| matches!((a, b), (Some(x), Some(y)) if Superblock { mirror: false, ..x } != Superblock { mirror: false, ..y });
        let disagreement = differ(d0, e0) || differ(d1, e1);
        Ok((
            sb,
            MountReport {
                copies: [p0, p1, m0, m1],
                disagreement,
            },
        ))
    }

    /// La table des domaines, vérifiée.
    pub(crate) fn load_domains(&self) -> Result<Vec<Domain>, Error> {
        self.load_domains_within(&mut Budget::new(8192))
    }

    /// Le seul enregistrement du domaine `index`, lu de la table sous le
    /// budget de l'appelant : ni la table entière, ni sa validation
    /// d'ensemble (le lecteur seul verrouillé le demande à chaque lecture
    /// d'un fichier sans nonce ; troisième relecture de la 0.21.8, m6).
    /// Un domaine qui n'est pas dans la table est une corruption.
    pub(crate) fn domain_record(&self, index: u32, budget: &mut Budget) -> Result<Domain, Error> {
        let bad = corrupt(0, OBJ_DOMAINS);
        let node = self.node_any(OBJ_DOMAINS, budget)?;
        let at = u64::from(index).saturating_mul(DOMAIN_SIZE as u64);
        let mut record = [0u8; DOMAIN_SIZE];
        if at.saturating_add(DOMAIN_SIZE as u64) > node.size
            || self.read_content(&node, at, &mut record, budget)? != DOMAIN_SIZE
        {
            return Err(corrupt(0, OBJ_DOMAINS)(FormatError::UnknownDomain));
        }
        Domain::decode(&record).map_err(bad)
    }

    /// [`Self::load_domains`], lectures débitées de `budget`.
    pub(crate) fn load_domains_within(&self, budget: &mut Budget) -> Result<Vec<Domain>, Error> {
        let node = self.node_any(OBJ_DOMAINS, budget)?;
        let bad = corrupt(0, OBJ_DOMAINS);
        // Borne vérifiée avant d'allouer : 32 768 domaines de 128 octets.
        let size = usize::try_from(node.size)
            .ok()
            .filter(|s| *s as u64 <= MAX_DOMAINS.saturating_mul(DOMAIN_SIZE as u64))
            .ok_or_else(|| bad(FormatError::BadSize))?;
        let mut buf = vec![0u8; size];
        self.read_content(&node, 0, &mut buf, budget)?;
        let list = buf
            .chunks_exact(DOMAIN_SIZE)
            .filter_map(|c| c.first_chunk::<DOMAIN_SIZE>())
            .map(Domain::decode)
            .collect::<Result<Vec<_>, _>>()
            .map_err(&bad)?;
        validate_domains(&list).map_err(&bad)?;
        Ok(list)
    }

    /// Superbloc monté.
    pub const fn superblock(&self) -> &Superblock {
        &self.sb
    }

    /// Rapport du montage.
    pub const fn report(&self) -> &MountReport {
        &self.report
    }

    /// Périphérique sous-jacent.
    pub const fn device(&self) -> &D {
        &self.dev
    }

    /// Rend le périphérique.
    pub fn into_device(self) -> D {
        self.dev
    }

    /// Géométrie du volume monté.
    pub const fn volume(&self) -> Volume {
        self.sb.volume()
    }

    /// Lit un bloc brut après avoir débité le budget.
    pub(crate) fn read_raw(&self, block: u64, budget: &mut Budget) -> Result<Block, Error> {
        budget.take(1)?;
        let mut b = [0u8; BLOCK_SIZE];
        self.dev.read_block(block, &mut b).map_err(|_| Error::Io)?;
        Ok(b)
    }

    /// Lit et vérifie un bloc désigné par `ptr` (genre et niveau attendus).
    pub(crate) fn read_meta(
        &self,
        ptr: &Pointer,
        kind: BlockKind,
        level: u8,
        object: u64,
        budget: &mut Budget,
    ) -> Result<Block, Error> {
        ptr.check(&self.volume(), kind, level)
            .map_err(corrupt(ptr.block, object))?;
        let b = self.read_raw(ptr.block, budget)?;
        if crc32c(&b) != ptr.checksum {
            return Err(corrupt(ptr.block, object)(FormatError::BadChecksum));
        }
        Ok(b)
    }

    /// Pointeur du nœud de l'objet `id`, par la table des objets.
    pub(crate) fn node_pointer_any(&self, id: u64, budget: &mut Budget) -> Result<Pointer, Error> {
        if id == 0 || id >= self.sb.next_object {
            return Err(Error::NotFound);
        }
        self.table_entry(id, budget)
    }

    /// Entrée de la table des objets pour `id`, quoi qu'annonce le
    /// superbloc comme prochain identifiant.
    pub(crate) fn table_entry(&self, id: u64, budget: &mut Budget) -> Result<Pointer, Error> {
        let mut ptr = self.sb.object_table;
        let mut level = ptr.level;
        // Au-delà de ce que couvre la racine, le chiffre de `id` désignerait
        // l'entrée d'un autre objet.
        if id >= radix_capacity(level.saturating_add(1)) {
            return Err(Error::NotFound);
        }
        // Premier identifiant couvert par le bloc courant : l'en-tête de
        // chaque bloc doit le porter (5.7).
        let mut base = 0u64;
        // `level` décroît à chaque tour : au plus 7 tours.
        loop {
            let b = self.read_meta(&ptr, BlockKind::ObjectTable, level, 0, budget)?;
            check_radix(&b, &ptr, base).map_err(corrupt(ptr.block, 0))?;
            let digit = radix_digit(id, level);
            let child = radix_entry(&b, digit)
                .map_err(corrupt(ptr.block, 0))?
                .ok_or(Error::NotFound)?;
            match level.checked_sub(1) {
                Some(next) => {
                    base = base.saturating_add(digit.saturating_mul(radix_capacity(level)));
                    ptr = child;
                    level = next;
                }
                None => {
                    child
                        .check(&self.volume(), BlockKind::ObjectNode, 0)
                        .map_err(corrupt(ptr.block, id))?;
                    return Ok(child);
                }
            }
        }
    }

    /// Plus petit objet présent d'identifiant ≥ `id`, et son pointeur.
    /// Chaque reprise saute un sous-arbre vide entier.
    pub(crate) fn object_from(
        &self,
        mut id: u64,
        budget: &mut Budget,
    ) -> Result<Option<(u64, Pointer)>, Error> {
        'restart: while id < self.sb.next_object {
            let mut ptr = self.sb.object_table;
            let mut base = 0u64;
            loop {
                let level = ptr.level;
                let b = self.read_meta(&ptr, BlockKind::ObjectTable, level, 0, budget)?;
                let bad = corrupt(ptr.block, 0);
                check_radix(&b, &ptr, base).map_err(&bad)?;
                let unit = radix_capacity(level);
                let first = radix_digit(id, level);
                let mut found = None;
                for digit in first..RADIX_FANOUT {
                    if let Some(child) = radix_entry(&b, digit).map_err(&bad)? {
                        found = Some((digit, child));
                        break;
                    }
                }
                let Some((digit, child)) = found else {
                    // Plus rien sous ce bloc : reprise après lui.
                    id = base.saturating_add(RADIX_FANOUT.saturating_mul(unit));
                    continue 'restart;
                };
                base = base.saturating_add(digit.saturating_mul(unit));
                id = id.max(base);
                if level == 0 {
                    child
                        .check(&self.volume(), BlockKind::ObjectNode, 0)
                        .map_err(corrupt(ptr.block, base))?;
                    return Ok(Some((base, child)));
                }
                ptr = child;
            }
        }
        Ok(None)
    }

    /// Bits de la feuille `leaf` de la carte d'espace, vérifiée ; `None`
    /// si elle est absente (tous libres).
    pub(crate) fn map_leaf(&self, leaf: u64, budget: &mut Budget) -> Result<Option<Block>, Error> {
        let mut ptr = self.sb.space_map;
        let mut pos = 0u64;
        loop {
            let level = ptr.level;
            let b = self.read_meta(&ptr, BlockKind::SpaceMap, level, 0, budget)?;
            check_radix(&b, &ptr, pos).map_err(corrupt(ptr.block, 0))?;
            let digit = radix_digit(leaf, level);
            let Some(child) = radix_entry(&b, digit).map_err(corrupt(ptr.block, 0))? else {
                return Ok(None);
            };
            if level == 0 {
                let bits = self.read_meta(&child, BlockKind::Bitmap, 0, 0, budget)?;
                check_bitmap(&bits, &child, leaf).map_err(corrupt(child.block, 0))?;
                return Ok(Some(bits));
            }
            pos = pos.saturating_add(digit.saturating_mul(radix_capacity(level)));
            ptr = child;
        }
    }

    /// Pointeur du nœud d'un objet public (racine ou objet ordinaire).
    pub fn node_pointer(&self, id: u64, budget: &mut Budget) -> Result<Pointer, Error> {
        public_id(id)?;
        self.node_pointer_any(id, budget)
    }

    /// Nœud vérifié d'un objet quelconque (objets réservés compris).
    pub(crate) fn node_any(&self, id: u64, budget: &mut Budget) -> Result<ObjectNode, Error> {
        let ptr = self.node_pointer_any(id, budget)?;
        self.node_at(&ptr, id, budget)
    }

    /// Nœud vérifié désigné par `ptr`, qui doit porter l'identifiant `id`.
    pub(crate) fn node_at(
        &self,
        ptr: &Pointer,
        id: u64,
        budget: &mut Budget,
    ) -> Result<ObjectNode, Error> {
        let ptr = *ptr;
        let b = self.read_meta(&ptr, BlockKind::ObjectNode, 0, id, budget)?;
        let bad = corrupt(ptr.block, id);
        NodeHeader::read(&b)
            .and_then(|h| h.check(&ptr, id))
            .map_err(&bad)?;
        ObjectNode::decode(&b).map_err(bad)
    }

    pub(crate) fn node(&self, id: u64, budget: &mut Budget) -> Result<ObjectNode, Error> {
        public_id(id)?;
        self.node_any(id, budget)
    }

    /// Métadonnées d'un objet.
    pub fn stat(&self, id: u64, budget: &mut Budget) -> Result<Stat, Error> {
        let n = self.node(id, budget)?;
        let dates = n.dates();
        Ok(Stat {
            id,
            kind: n.kind,
            size: n.size,
            created: dates.created,
            modified: dates.modified,
            parent: n.parent,
            domain: n.domain,
            blocks: n.blocks,
        })
    }

    /// Lit jusqu'à `buf.len()` octets du fichier `id` à partir de `offset` ;
    /// rend le nombre d'octets lus (0 à la fin du fichier).
    pub fn read_at(
        &self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        budget: &mut Budget,
    ) -> Result<usize, Error> {
        let node = self.node(id, budget)?;
        if node.kind != ObjectKind::File {
            return Err(Error::NotAFile);
        }
        self.read_content(&node, offset, buf, budget)
    }

    /// Lit le contenu d'un fichier ou de la table des domaines.
    pub(crate) fn read_content(
        &self,
        node: &ObjectNode,
        offset: u64,
        buf: &mut [u8],
        budget: &mut Budget,
    ) -> Result<usize, Error> {
        // À la fin du fichier, `avail` vaut 0 et la suite lit 0 octet.
        let Some(avail) = node.size.checked_sub(offset) else {
            return Ok(0);
        };
        let len = usize::try_from(avail).map_or(buf.len(), |a| a.min(buf.len()));
        let Some(out) = buf.get_mut(..len) else {
            return Ok(0);
        };
        let end = offset.saturating_add(len as u64);
        // Un fichier en clair dans un domaine qui chiffre : falsifié hors
        // ligne (constat A1), rien n'en est rendu. Déverrouillé, le
        // trousseau dit quels domaines chiffrent ; verrouillé, c'est la
        // table des domaines, relue (relecture de la 0.21.7, m5) — sur un
        // volume chiffré seulement, et pour un fichier sans nonce.
        if node.kind == ObjectKind::File
            && node.id >= FIRST_USER_OBJECT
            && node.object_nonce.is_none()
            && self.sb.encrypted()
        {
            let encrypts = match &self.keys {
                Some(k) => k.has_domain(node.domain),
                // Table illisible, budget épuisé ou domaine qui n'y est
                // pas : l'erreur, jamais le contenu.
                None => self.domain_record(node.domain, budget)?.encrypted(),
            };
            if encrypts {
                return Err(corrupt(0, node.id)(FormatError::CipherMismatch));
            }
        }
        // Scellé et sans clé : refusé avant toute lecture, quel que soit
        // le rangement (liste ou arbre).
        if node.object_nonce.is_some() && len > 0 {
            self.keyring()?;
        }
        let opened;
        match &node.content {
            NodeContent::Inline(stored) => {
                let data = match self.place(node) {
                    Some(place) => {
                        opened = place.open_inline(self.keyring()?, stored)?;
                        &opened
                    }
                    None => stored,
                };
                let start = usize::try_from(offset).map_err(|_| Error::NotFound)?;
                let src = start
                    .checked_add(len)
                    .and_then(|e| data.get(start..e))
                    .ok_or(Error::NotFound)?;
                out.copy_from_slice(src);
                return Ok(len);
            }
            NodeContent::Directory(_) => return Err(Error::NotAFile),
            NodeContent::Extents(_) | NodeContent::ExtentTree(_) => {}
        }
        out.fill(0);
        // Refusée en route (étendue qui ne s'authentifie pas, somme fausse,
        // budget), la lecture ne laisse rien de ce qu'elle avait déjà
        // copié : le tampon est remis à zéro (0.21.1, relecture A5).
        if let Err(e) = self.extents_into(node, offset, end, out, budget) {
            out.fill(0);
            return Err(e);
        }
        Ok(len)
    }

    /// Copie dans `out` les étendues de `node` qui couvrent
    /// `offset..end` ; `out` est déjà à zéro (les trous le restent).
    fn extents_into(
        &self,
        node: &ObjectNode,
        offset: u64,
        end: u64,
        out: &mut [u8],
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let mut logical = offset / BLOCK_SIZE_U64;
        while logical.saturating_mul(BLOCK_SIZE_U64) < end {
            let Some(e) = self.next_extent(node, logical, budget)? else {
                break;
            };
            let e_start = u64::from(e.logical).saturating_mul(BLOCK_SIZE_U64);
            if e_start >= end {
                break;
            }
            let data = self.read_extent(&e, node, budget)?;
            let from = e_start.max(offset);
            let to = e.logical_end().saturating_mul(BLOCK_SIZE_U64).min(end);
            copy_range(&data, e_start, from, to, out, offset);
            logical = e.logical_end();
        }
        Ok(())
    }

    /// Première étendue du fichier qui finit après le bloc logique `l`.
    pub(crate) fn next_extent(
        &self,
        node: &ObjectNode,
        l: u64,
        budget: &mut Budget,
    ) -> Result<Option<Extent>, Error> {
        match &node.content {
            NodeContent::Extents(list) => Ok(list.iter().find(|e| e.logical_end() > l).copied()),
            NodeContent::ExtentTree(root) => self.tree_next_extent(node, root, l, budget),
            _ => Ok(None),
        }
    }

    /// Recherche dans l'arbre d'étendues. Chaque descente suit des niveaux
    /// strictement décroissants ; chaque reprise part d'une clé strictement
    /// plus grande (la borne haute du sous-arbre épuisé).
    fn tree_next_extent(
        &self,
        node: &ObjectNode,
        root: &Pointer,
        l: u64,
        budget: &mut Budget,
    ) -> Result<Option<Extent>, Error> {
        let limit = blocks_for(node.size);
        let mut key = l;
        loop {
            let mut ptr = *root;
            let mut level = root.level;
            let mut lower = 0u64;
            let mut upper: Option<u64> = None;
            // La racine n'a pas de clé qui la désigne ; tout autre nœud
            // commence exactement à la clé de son parent (5.10).
            let mut exact = false;
            loop {
                let b = self.read_meta(&ptr, BlockKind::ExtentTree, level, node.id, budget)?;
                let bad = corrupt(ptr.block, node.id);
                let (h, en) = ExtentNode::decode(&b).map_err(&bad)?;
                h.check(&ptr, node.id).map_err(&bad)?;
                match en {
                    ExtentNode::Inner(list) => {
                        let keys: Vec<u64> = list.iter().map(|(k, _)| u64::from(*k)).collect();
                        check_bounds(&keys, &lower, upper.as_ref(), exact).map_err(&bad)?;
                        exact = true;
                        let i = child_index(&keys, &key);
                        let (k, child) = list.get(i).copied().ok_or(bad(FormatError::Truncated))?;
                        lower = u64::from(k);
                        if let Some(next) = keys.get(i.saturating_add(1)) {
                            upper = Some(*next);
                        }
                        ptr = child;
                        level = level.checked_sub(1).ok_or(bad(FormatError::BadLevel))?;
                    }
                    ExtentNode::Leaf(list) => {
                        let keys: Vec<u64> = list.iter().map(|e| u64::from(e.logical)).collect();
                        check_bounds(&keys, &lower, upper.as_ref(), exact).map_err(&bad)?;
                        let vol = self.volume();
                        for e in &list {
                            // Bornes basses : `check_bounds` (clés triées).
                            let hi = upper.unwrap_or(u64::MAX).min(limit);
                            if e.logical_end() > hi {
                                return Err(bad(FormatError::ExtentBeyondSize));
                            }
                            e.check(&vol).map_err(&bad)?;
                        }
                        if let Some(e) = list.iter().find(|e| e.logical_end() > key) {
                            return Ok(Some(*e));
                        }
                        match upper {
                            Some(u) => {
                                key = u;
                                break;
                            }
                            None => return Ok(None),
                        }
                    }
                }
            }
        }
    }

    /// Lit une étendue entière du fichier `node`, vérifie sa somme et,
    /// si le fichier est chiffré, l'authentifie et la déchiffre.
    pub(crate) fn read_extent(
        &self,
        e: &Extent,
        node: &ObjectNode,
        budget: &mut Budget,
    ) -> Result<Vec<u8>, Error> {
        let place = self.place(node);
        let keys = match place {
            Some(_) => Some(self.keyring()?),
            None => None,
        };
        let mut data = self.read_raw_extent(e, node.id, budget)?;
        match (place, keys, &e.seal) {
            (None, _, None) => {}
            (Some(p), Some(k), Some(seal)) => p.open_extent(k, seal, e.logical, &mut data)?,
            _ => return Err(corrupt(e.physical, node.id)(FormatError::CipherMismatch)),
        }
        Ok(data)
    }

    /// Lit une étendue entière telle qu'elle est écrite et vérifie sa
    /// somme (le chiffré, pour une étendue scellée).
    pub(crate) fn read_raw_extent(
        &self,
        e: &Extent,
        object: u64,
        budget: &mut Budget,
    ) -> Result<Vec<u8>, Error> {
        e.check(&self.volume())
            .map_err(corrupt(e.physical, object))?;
        budget.take(u64::from(e.length))?;
        let mut data = vec![0u8; usize::from(e.length).saturating_mul(BLOCK_SIZE)];
        for (i, chunk) in data.chunks_exact_mut(BLOCK_SIZE).enumerate() {
            let mut b = [0u8; BLOCK_SIZE];
            self.dev
                .read_block(e.physical.saturating_add(i as u64), &mut b)
                .map_err(|_| Error::Io)?;
            chunk.copy_from_slice(&b);
        }
        if crc32c(&data) != e.checksum {
            return Err(corrupt(e.physical, object)(FormatError::BadChecksum));
        }
        Ok(data)
    }

    /// Toutes les étendues d'un fichier, dans l'ordre.
    pub fn extents(&self, id: u64, budget: &mut Budget) -> Result<Vec<Extent>, Error> {
        let node = self.node(id, budget)?;
        self.extents_of(&node, budget)
    }

    pub(crate) fn extents_of(
        &self,
        node: &ObjectNode,
        budget: &mut Budget,
    ) -> Result<Vec<Extent>, Error> {
        if let NodeContent::ExtentTree(root) = &node.content {
            return self.tree_extents(node, root, budget);
        }
        let mut out = Vec::new();
        let mut l = 0u64;
        while let Some(e) = self.next_extent(node, l, budget)? {
            l = e.logical_end();
            out.push(e);
        }
        Ok(out)
    }

    /// Toutes les étendues d'un arbre, parcouru dans l'ordre, chaque nœud
    /// lu une fois (0.20.0) : mêmes vérifications et même suite que des
    /// recherches répétées par [`Self::next_extent`], qui relisaient la
    /// descente entière pour chaque étendue — le chargement d'un gros
    /// fichier coûtait autant de lectures que d'étendues fois la hauteur,
    /// et butait sur la borne de la mémoire en attente bien avant elle.
    fn tree_extents(
        &self,
        node: &ObjectNode,
        root: &Pointer,
        budget: &mut Budget,
    ) -> Result<Vec<Extent>, Error> {
        let limit = blocks_for(node.size);
        let vol = self.volume();
        let mut out = Vec::new();
        let mut l = 0u64;
        // Nœuds à lire, le prochain en haut de la pile : pointeur, niveau
        // attendu, bornes de ses clés, et si la première doit valoir la
        // borne basse (tout nœud sauf la racine, 5.10).
        let mut stack = vec![(*root, root.level, 0u64, None::<u64>, false)];
        while let Some((ptr, level, lower, upper, exact)) = stack.pop() {
            let b = self.read_meta(&ptr, BlockKind::ExtentTree, level, node.id, budget)?;
            let bad = corrupt(ptr.block, node.id);
            let (h, en) = ExtentNode::decode(&b).map_err(&bad)?;
            h.check(&ptr, node.id).map_err(&bad)?;
            match en {
                ExtentNode::Inner(list) => {
                    let keys: Vec<u64> = list.iter().map(|(k, _)| u64::from(*k)).collect();
                    check_bounds(&keys, &lower, upper.as_ref(), exact).map_err(&bad)?;
                    let child_level = level.checked_sub(1).ok_or(bad(FormatError::BadLevel))?;
                    for (i, (k, child)) in list.iter().enumerate().rev() {
                        let up = keys.get(i.saturating_add(1)).copied().or(upper);
                        stack.push((*child, child_level, u64::from(*k), up, true));
                    }
                }
                ExtentNode::Leaf(list) => {
                    let keys: Vec<u64> = list.iter().map(|e| u64::from(e.logical)).collect();
                    check_bounds(&keys, &lower, upper.as_ref(), exact).map_err(&bad)?;
                    let hi = upper.unwrap_or(u64::MAX).min(limit);
                    for e in &list {
                        if e.logical_end() > hi {
                            return Err(bad(FormatError::ExtentBeyondSize));
                        }
                        e.check(&vol).map_err(&bad)?;
                    }
                    for e in list {
                        if e.logical_end() > l {
                            l = e.logical_end();
                            out.push(e);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Blocs des nœuds d'un arbre d'étendues que [`Self::extents_of`] a
    /// déjà validé, ajoutés à `out` ; seuls les nœuds internes sont relus.
    pub(crate) fn extent_tree_blocks(
        &self,
        root: &Pointer,
        object: u64,
        out: &mut Vec<(u64, u64)>,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let mut stack = vec![*root];
        while let Some(ptr) = stack.pop() {
            out.push((ptr.block, 1));
            if ptr.level == 0 {
                continue;
            }
            let b = self.read_meta(&ptr, BlockKind::ExtentTree, ptr.level, object, budget)?;
            let bad = corrupt(ptr.block, object);
            let (h, en) = ExtentNode::decode(&b).map_err(&bad)?;
            h.check(&ptr, object).map_err(&bad)?;
            if let ExtentNode::Inner(list) = en {
                for (_, child) in list {
                    // Le niveau décroît strictement : le parcours finit.
                    if child.level.checked_add(1) != Some(ptr.level) {
                        return Err(bad(FormatError::BadLevel));
                    }
                    stack.push(child);
                }
            }
        }
        Ok(())
    }

    /// Cherche `name` dans le dossier `dir` ; dans un dossier aux noms
    /// chiffrés, [`Error::Locked`] avant le déverrouillage.
    pub fn lookup(
        &self,
        dir: u64,
        name: &[u8],
        budget: &mut Budget,
    ) -> Result<(u64, ObjectKind), Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        let node = self.node(dir, budget)?;
        let found = match self.names_of(&node)? {
            Some(names) => crate::noms::find(&names, name, |after, max| {
                self.list_raw(&node, Some(after), max, budget)
            })?,
            None => self.lookup_raw(&node, name, budget)?,
        };
        let found = found.ok_or(Error::NotFound)?;
        self.vouch(&node, core::slice::from_ref(&found), budget)?;
        Ok((found.object, found.kind))
    }

    /// Vérifie chaque entrée de `entries`, lues du dossier `dir`, contre
    /// le nœud de l'objet qu'elle désigne : voir [`vouch`].
    pub(crate) fn vouch(
        &self,
        dir: &ObjectNode,
        entries: &[DirEntry],
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let at = Seat::of(dir);
        for e in entries {
            let child = self.node(e.object, budget).map_err(missing(e.object))?;
            vouch(dir.id, at, e, Seat::of(&child))?;
        }
        Ok(())
    }

    /// Entrées du dossier `dir` dont le nom suit `after` (toutes si `None`),
    /// au plus `max` (plafonné à [`MAX_LIST`]) : dans l'ordre des octets,
    /// ou, dans un dossier aux noms chiffrés, dans l'ordre de leurs
    /// hachages ([`Error::Locked`] avant le déverrouillage : aucun nom ne
    /// sort sans la clé).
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
        let node = self.node(dir, budget)?;
        let list = match self.names_of(&node)? {
            Some(names) => crate::noms::list(&names, after, max, |a, m| {
                self.list_raw(&node, Some(a), m, budget)
            }),
            None => crate::noms::clear(dir, self.list_raw(&node, after, max, budget)?),
        }?;
        self.vouch(&node, &list, budget)?;
        Ok(list)
    }

    /// La clé des noms du dossier `node` s'ils sont chiffrés ;
    /// [`Error::NotADirectory`], [`Error::Locked`].
    pub(crate) fn names_of(
        &self,
        node: &ObjectNode,
    ) -> Result<Option<crate::crypt::NameKey>, Error> {
        if node.kind != ObjectKind::Directory {
            return Err(Error::NotADirectory);
        }
        node.object_nonce
            .map(|nonce| self.keyring()?.names(node.domain, node.id, &nonce))
            .transpose()
    }

    /// L'entrée de nom stocké `name` du dossier `node`.
    pub(crate) fn lookup_raw(
        &self,
        node: &ObjectNode,
        name: &[u8],
        budget: &mut Budget,
    ) -> Result<Option<DirEntry>, Error> {
        let NodeContent::Directory(root) = &node.content else {
            return Err(Error::NotADirectory);
        };
        let Some(root) = root else {
            return Ok(None);
        };
        let (leaf, _) = self.dir_descend(node.id, root, name, budget)?;
        Ok(leaf.into_iter().find(|e| e.name == name))
    }

    /// Entrées stockées du dossier `node` de nom strictement supérieur à
    /// `after` (toutes si `None` ou vide), au plus `max` (plafonné à
    /// [`MAX_LIST`]), dans l'ordre des octets.
    pub(crate) fn list_raw(
        &self,
        node: &ObjectNode,
        after: Option<&[u8]>,
        max: usize,
        budget: &mut Budget,
    ) -> Result<Vec<DirEntry>, Error> {
        let NodeContent::Directory(root) = &node.content else {
            return Err(Error::NotADirectory);
        };
        let after = after.filter(|a| !a.is_empty());
        let max = max.min(MAX_LIST);
        let mut out = Vec::new();
        let Some(root) = root else {
            return Ok(out);
        };
        let mut key: Vec<u8> = after.map(<[u8]>::to_vec).unwrap_or_default();
        while out.len() < max {
            let (leaf, upper) = self.dir_descend(node.id, root, &key, budget)?;
            for e in leaf {
                if out.len() < max && after.is_none_or(|a| e.name.as_slice() > a) {
                    out.push(e);
                }
            }
            match upper {
                Some(u) => key = u,
                None => break,
            }
        }
        Ok(out)
    }

    /// Descend l'arbre du dossier `dir` vers la feuille qui couvrirait
    /// `key` ; rend la feuille et la borne haute de son sous-arbre.
    pub(crate) fn dir_descend(
        &self,
        dir: u64,
        root: &Pointer,
        key: &[u8],
        budget: &mut Budget,
    ) -> Result<(Vec<DirEntry>, Option<Vec<u8>>), Error> {
        let mut ptr = *root;
        let mut level = root.level;
        let mut lower: Vec<u8> = Vec::new();
        let mut upper: Option<Vec<u8>> = None;
        let mut exact = false;
        loop {
            let b = self.read_meta(&ptr, BlockKind::DirTree, level, dir, budget)?;
            let bad = corrupt(ptr.block, dir);
            let (h, dn) = DirNode::decode(&b).map_err(&bad)?;
            h.check(&ptr, dir).map_err(&bad)?;
            match dn {
                DirNode::Inner(list) => {
                    let keys: Vec<&[u8]> = list.iter().map(|(k, _)| k.as_slice()).collect();
                    check_bounds(&keys, lower.as_slice(), upper.as_deref(), exact).map_err(&bad)?;
                    exact = true;
                    let i = child_index(&keys, &key);
                    let next_upper = keys.get(i.saturating_add(1)).map(|k| k.to_vec());
                    let (k, child) = list.into_iter().nth(i).ok_or(bad(FormatError::Truncated))?;
                    lower = k;
                    if next_upper.is_some() {
                        upper = next_upper;
                    }
                    ptr = child;
                    level = level.checked_sub(1).ok_or(bad(FormatError::BadLevel))?;
                }
                DirNode::Leaf(list) => {
                    let keys: Vec<&[u8]> = list.iter().map(|e| e.name.as_slice()).collect();
                    check_bounds(&keys, lower.as_slice(), upper.as_deref(), exact).map_err(&bad)?;
                    return Ok((list, upper));
                }
            }
        }
    }

    /// Résout un chemin depuis la racine : composants séparés par `/`
    /// (les composants vides sont ignorés) ; `.` et `..` sont refusés.
    pub fn resolve(&self, path: &[u8], budget: &mut Budget) -> Result<(u64, ObjectKind), Error> {
        if path.len() > MAX_PATH_LEN {
            return Err(Error::InvalidName);
        }
        let mut cur = (OBJ_ROOT, ObjectKind::Directory);
        for comp in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            validate_name(comp).map_err(|_| Error::InvalidName)?;
            if cur.1 != ObjectKind::Directory {
                return Err(Error::NotADirectory);
            }
            cur = self.lookup(cur.0, comp, budget)?;
        }
        // Le genre rendu est celui du nœud, pas seulement celui de l'entrée
        // (5.10 : ils doivent être égaux).
        if cur.0 != OBJ_ROOT && self.node(cur.0, budget)?.kind != cur.1 {
            return Err(corrupt(0, cur.0)(FormatError::BadObjectKind));
        }
        Ok(cur)
    }
}

/// Indice de l'enfant qui couvre `key` : le dernier dont la clé est ≤ `key`,
/// ou le premier.
fn child_index<K: Ord + ?Sized, T: core::borrow::Borrow<K>>(keys: &[T], key: &K) -> usize {
    keys.iter().rposition(|k| k.borrow() <= key).unwrap_or(0)
}

/// Les clés d'un nœud sont dans `[lower, upper)` (déjà strictement
/// croissantes : vérifié au décodage) ; si `exact` (tout nœud sauf la
/// racine), la première égale `lower`, la clé qui désigne le nœud (5.10).
pub(crate) fn check_bounds<K: Ord + ?Sized, T: core::borrow::Borrow<K>>(
    keys: &[T],
    lower: &K,
    upper: Option<&K>,
    exact: bool,
) -> Result<(), FormatError> {
    if keys
        .first()
        .is_some_and(|k| k.borrow() < lower || (exact && k.borrow() != lower))
    {
        return Err(FormatError::KeyOutOfBounds);
    }
    if let (Some(last), Some(up)) = (keys.last(), upper)
        && last.borrow() >= up
    {
        return Err(FormatError::KeyOutOfBounds);
    }
    Ok(())
}

/// Copie `[from, to)` (octets du fichier) depuis les données d'une étendue
/// commençant à `e_start`, dans `out` qui commence à `offset`.
pub(crate) fn copy_range(
    data: &[u8],
    e_start: u64,
    from: u64,
    to: u64,
    out: &mut [u8],
    offset: u64,
) {
    let (Ok(src), Ok(dst), Ok(n)) = (
        usize::try_from(from.saturating_sub(e_start)),
        usize::try_from(from.saturating_sub(offset)),
        usize::try_from(to.saturating_sub(from)),
    ) else {
        return;
    };
    if let (Some(s), Some(d)) = (
        src.checked_add(n).and_then(|e| data.get(src..e)),
        dst.checked_add(n).and_then(|e| out.get_mut(dst..e)),
    ) {
        d.copy_from_slice(s);
    }
}
