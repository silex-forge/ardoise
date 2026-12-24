//! Lecture à travers l'écrivain : modifications en attente comprises, et
//! noms des dossiers chiffrés traduits (0.21.0, module `noms`).

use alloc::vec::Vec;

use ardoise_format::{
    DirEntry, FIRST_USER_OBJECT, FormatError, OBJ_ROOT, ObjectKind, ObjectNode, validate_name,
};

use super::{Body, FsWriter, Obj, measure, read_exts, read_leaf};
use crate::crypt::NameKey;
use crate::fs::{Seat, corrupt, missing, public_id, vouch};
use crate::{BlockDevice, Budget, Error, MAX_LIST, MAX_PATH_LEN, Stat};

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
        let dates = o.node.dates();
        Ok(Stat {
            id,
            kind: o.node.kind,
            size: o.node.size,
            created: dates.created,
            modified: dates.modified,
            parent: o.node.parent,
            domain: o.node.domain,
            blocks: measure(o).blocks,
        })
    }

    /// Cherche `name` dans le dossier `dir`, modifications en attente
    /// comprises.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::NotADirectory`], [`Error::Locked`]
    /// (dossier aux noms chiffrés, volume verrouillé)…
    pub fn lookup(
        &self,
        dir: u64,
        name: &[u8],
        budget: &mut Budget,
    ) -> Result<(u64, ObjectKind), Error> {
        self.find_stored(dir, name, budget)?
            .map(|e| (e.object, e.kind))
            .ok_or(Error::NotFound)
    }

    /// Entrées du dossier `dir` après `after`, au plus `max` (plafonné à
    /// [`MAX_LIST`]), modifications en attente comprises ; dans un dossier
    /// aux noms chiffrés, dans l'ordre de leurs hachages.
    ///
    /// # Errors
    /// [`Error::NotADirectory`], [`Error::Locked`]…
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
        let list = match self.dir_names(dir, budget)? {
            Some(names) => crate::noms::list(&names, after, max, |a, m| {
                self.list_from(dir, a, false, m, budget)
            }),
            None => crate::noms::clear(
                dir,
                self.list_from(dir, after.unwrap_or(&[]), false, max, budget)?,
            ),
        }?;
        self.vouch(dir, &list, budget)?;
        Ok(list)
    }

    /// [`Self::list`] sans confronter les entrées aux objets qu'elles
    /// désignent : pour chercher qui nomme un objet ([`FsWriter::reclaim`]).
    pub(crate) fn list_unvouched(
        &self,
        dir: u64,
        after: Option<&[u8]>,
        max: usize,
        budget: &mut Budget,
    ) -> Result<Vec<DirEntry>, Error> {
        match self.dir_names(dir, budget)? {
            Some(names) => crate::noms::list(&names, after, max, |a, m| {
                self.list_from(dir, a, false, m, budget)
            }),
            None => crate::noms::clear(
                dir,
                self.list_from(dir, after.unwrap_or(&[]), false, max, budget)?,
            ),
        }
    }

    /// La place de l'objet `id`, modifications en attente comprises.
    pub(crate) fn seat(&self, id: u64, budget: &mut Budget) -> Result<Seat, Error> {
        public_id(id)?;
        match self.dirty.get(&id) {
            Some(o) if o.removed => Err(Error::NotFound),
            Some(o) => Ok(Seat::of(&o.node)),
            None => Ok(Seat::of(&self.fs.node_any(id, budget)?)),
        }
    }

    /// Vérifie chaque entrée de `entries`, lues du dossier `dir`, contre
    /// le nœud de l'objet qu'elle désigne : voir [`vouch`].
    fn vouch(&self, dir: u64, entries: &[DirEntry], budget: &mut Budget) -> Result<(), Error> {
        if entries.is_empty() {
            return Ok(());
        }
        let at = self.seat(dir, budget)?;
        for e in entries {
            let child = self.seat(e.object, budget).map_err(missing(e.object))?;
            vouch(dir, at, e, child)?;
        }
        Ok(())
    }

    /// Le nœud `node` est chiffré comme son domaine le veut (la règle de
    /// la vérification complète, appliquée à l'exécution : constat A1 de
    /// l'audit du 2026-12-24) : un fichier est scellé si et seulement si
    /// son domaine chiffre ; un dossier n'a de noms scellés que dans un
    /// domaine qui chiffre. Sinon, le nœud a été réécrit hors ligne : rien
    /// n'en est lu, rien n'y est écrit (le contenu partirait en clair).
    pub(crate) fn cipher_agrees(&self, node: &ObjectNode) -> Result<(), Error> {
        self.cipher_agrees_with(
            node.id,
            (node.domain, node.object_nonce.is_some(), node.kind),
        )
    }

    /// [`Self::cipher_agrees`] sur les seuls champs qui comptent.
    pub(crate) fn cipher_agrees_with(
        &self,
        id: u64,
        (domain, sealed, kind): (u32, bool, ObjectKind),
    ) -> Result<(), Error> {
        let domain = usize::try_from(domain)
            .ok()
            .and_then(|i| self.domains.get(i))
            .is_some_and(ardoise_format::Domain::encrypted);
        let file = kind == ObjectKind::File && id >= FIRST_USER_OBJECT;
        let bad = if file {
            sealed != domain
        } else {
            sealed && !domain
        };
        if bad {
            return Err(corrupt(0, id)(FormatError::CipherMismatch));
        }
        Ok(())
    }

    /// L'entrée stockée du nom clair `name` dans `dir`, s'il y est,
    /// confrontée à l'objet qu'elle désigne.
    pub(crate) fn find_stored(
        &self,
        dir: u64,
        name: &[u8],
        budget: &mut Budget,
    ) -> Result<Option<DirEntry>, Error> {
        let found = self.find_raw(dir, name, budget)?;
        if let Some(e) = &found {
            self.vouch(dir, core::slice::from_ref(e), budget)?;
        }
        Ok(found)
    }

    /// L'entrée stockée de `name` dans `dir`, telle qu'elle est : rien
    /// n'est exigé de l'objet désigné (pour [`FsWriter::detach`]).
    pub(crate) fn find_raw(
        &self,
        dir: u64,
        name: &[u8],
        budget: &mut Budget,
    ) -> Result<Option<DirEntry>, Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        let found = match self.dir_names(dir, budget)? {
            Some(names) => crate::noms::find(&names, name, |a, m| {
                self.list_from(dir, a, false, m, budget)
            })?,
            None => self
                .list_from(dir, name, true, 1, budget)?
                .into_iter()
                .find(|e| e.name == name),
        };
        Ok(found)
    }

    /// Le nœud du dossier `dir`, modifications en attente comprises.
    fn dir_node(&self, dir: u64, budget: &mut Budget) -> Result<ObjectNode, Error> {
        public_id(dir)?;
        let node = match self.dirty.get(&dir) {
            Some(o) if o.removed => return Err(Error::NotFound),
            Some(o) => o.node.clone(),
            None => self.fs.node_any(dir, budget)?,
        };
        if node.kind == ObjectKind::Directory {
            Ok(node)
        } else {
            Err(Error::NotADirectory)
        }
    }

    /// La clé des noms de `dir` s'ils sont chiffrés.
    pub(crate) fn dir_names(
        &self,
        dir: u64,
        budget: &mut Budget,
    ) -> Result<Option<NameKey>, Error> {
        let node = self.dir_node(dir, budget)?;
        self.fs.names_of(&node)
    }

    /// Entrées stockées de nom > `key` (≥ si `inclusive`).
    pub(crate) fn list_from(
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
            _ => {
                let node = self.dir_node(dir, budget)?;
                return if inclusive {
                    Ok(self
                        .fs
                        .lookup_raw(&node, key, budget)?
                        .into_iter()
                        .collect())
                } else {
                    self.fs.list_raw(&node, Some(key), max, budget)
                };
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
        let (node, f) = match self.dirty.get(&id) {
            Some(o) if o.removed => return Err(Error::NotFound),
            Some(Obj {
                node,
                body: Body::File(f),
                ..
            }) => (node, f),
            Some(o) if o.node.kind != ObjectKind::File => return Err(Error::NotAFile),
            _ => {
                let node = self.fs.node(id, budget)?;
                if node.kind != ObjectKind::File {
                    return Err(Error::NotAFile);
                }
                self.cipher_agrees(&node)?;
                return self.fs.read_content(&node, offset, buf, budget);
            }
        };
        self.cipher_agrees(node)?;
        let avail = usize::try_from(node.size.saturating_sub(offset)).unwrap_or(usize::MAX);
        let len = avail.min(buf.len());
        let out = buf.get_mut(..len).ok_or(Error::TooLarge)?;
        read_exts(&self.fs, node, &f.exts, offset, out, budget)?;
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
    //! Authenticité des noms chiffrés : des entrées falsifiées posées
    //! directement dans l'arbre d'un dossier (ce qu'un attaquant hors ligne
    //! ferait au disque) ne s'ouvrent pas.
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};
    use onyx_crypto::{EntropySource, RandomError};

    use crate::build::{BuildOptions, Dir, build};
    use crate::{Budget, Error, Filesystem, FsWriter, MemDevice, WriteOptions};

    /// Aléa des essais : un compteur mêlé (jamais une vraie clé).
    struct Counter(u64);

    impl EntropySource for Counter {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
            for b in out.iter_mut() {
                self.0 = self
                    .0
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                *b = self.0.to_le_bytes()[4];
            }
            Ok(())
        }
    }

    struct Setup {
        w: FsWriter<MemDevice>,
        prive: u64,
        other: u64,
        a: u64,
        b: u64,
    }

    fn setup() -> Setup {
        let mut dev = MemDevice::new(1024);
        let opts = BuildOptions {
            total_blocks: 1024,
            uuid: [3; 16],
            time: 1,
            reserved_blocks: None,
        };
        build(&mut dev, &Dir::new(), &opts).unwrap();
        let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
        w.set_entropy(Box::new(Counter(5))).unwrap();
        w.activate(b"phrase d'essai").unwrap();
        let bu = &mut Budget::new(1 << 20);
        let prive = w
            .create(OBJ_ROOT, b"prive", ObjectKind::Directory, bu)
            .unwrap();
        let d = w
            .create_encrypted_domain(u64::MAX, 0, 0, DomainKind::Config)
            .unwrap();
        w.set_domain(prive, d, bu).unwrap();
        let other = w
            .create(prive, b"autre", ObjectKind::Directory, bu)
            .unwrap();
        let a = w.create(prive, b"a", ObjectKind::File, bu).unwrap();
        let b = w.create(prive, b"b", ObjectKind::File, bu).unwrap();
        Setup {
            w,
            prive,
            other,
            a,
            b,
        }
    }

    fn stored(w: &FsWriter<MemDevice>, dir: u64, name: &[u8]) -> Vec<u8> {
        let bu = &mut Budget::new(1 << 20);
        w.find_stored(dir, name, bu).unwrap().unwrap().name
    }

    fn refused<T: core::fmt::Debug>(r: Result<T, Error>) {
        assert!(matches!(r, Err(Error::Integrity { .. })), "{r:?}");
    }

    #[test]
    #[cfg_attr(miri, ignore = "Argon2id de 64 Mio : hors de portée de Miri")]
    fn a_name_bound_to_another_object_or_kind_is_refused() {
        let mut s = setup();
        let bu = &mut Budget::new(1 << 20);
        let (sa, sb) = (stored(&s.w, s.prive, b"a"), stored(&s.w, s.prive, b"b"));
        // Deux entrées qui échangent leurs objets.
        s.w.dir_set(s.prive, &sa, Some((s.b, ObjectKind::File)), bu)
            .unwrap();
        s.w.dir_set(s.prive, &sb, Some((s.a, ObjectKind::File)), bu)
            .unwrap();
        refused(s.w.lookup(s.prive, b"a", bu));
        refused(s.w.list(s.prive, None, 8, bu));
        // Le genre changé.
        let mut s = setup();
        let sa = stored(&s.w, s.prive, b"a");
        s.w.dir_set(s.prive, &sa, Some((s.a, ObjectKind::Directory)), bu)
            .unwrap();
        refused(s.w.lookup(s.prive, b"a", bu));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Argon2id de 64 Mio : hors de portée de Miri")]
    fn a_name_copied_into_another_dir_is_refused() {
        let mut s = setup();
        let bu = &mut Budget::new(1 << 20);
        let sa = stored(&s.w, s.prive, b"a");
        s.w.dir_set(s.other, &sa, Some((s.a, ObjectKind::File)), bu)
            .unwrap();
        // Le hachage ne mène même pas au nom (il dépend du dossier) ; le
        // listage ouvre l'entrée et la refuse.
        assert_eq!(s.w.lookup(s.other, b"a", bu), Err(Error::NotFound));
        refused(s.w.list(s.other, None, 8, bu));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Argon2id de 64 Mio : hors de portée de Miri")]
    /// Cinq bits (début, empreinte, nonce, chiffré, étiquette) retournés
    /// sur disque, par l'écrivain puis par un lecteur après validation ;
    /// chaque bit, un à un, l'est par
    /// `crypt::tests::a_forged_name_is_refused_without_panic`.
    fn a_flipped_bit_in_a_stored_name_is_refused_through_the_engine() {
        let s0 = setup();
        let len = stored(&s0.w, s0.prive, b"a").len();
        drop(s0);
        for bit in [0usize, 130, 17 * 8, 41 * 8 + 3, (len - 1) * 8 + 7] {
            let mut s = setup();
            let bu = &mut Budget::new(1 << 20);
            let sa = stored(&s.w, s.prive, b"a");
            let mut forged = sa.clone();
            forged[bit / 8] ^= 1 << (bit % 8);
            s.w.dir_set(s.prive, &sa, None, bu).unwrap();
            s.w.dir_set(s.prive, &forged, Some((s.a, ObjectKind::File)), bu)
                .unwrap();
            refused(s.w.list(s.prive, None, 8, bu));
            // Validé puis relu par un lecteur déverrouillé : refusé aussi.
            s.w.sync().unwrap();
            let mut fs = Filesystem::mount(s.w.into_device()).unwrap();
            fs.unlock(crate::Secret::Passphrase(b"phrase d'essai"))
                .unwrap();
            refused(fs.list(s.prive, None, 8, bu));
        }
    }

    /// Une lecture de plusieurs étendues dont une suivante ne
    /// s'authentifie pas (étiquette changée, sommes justes : ce que la
    /// somme CRC ne voit pas) est refusée `Integrity`, et le tampon ne
    /// garde rien de ce qui avait été copié avant (0.21.1, relecture A5),
    /// par le lecteur comme par l'écrivain.
    #[test]
    #[cfg_attr(miri, ignore = "Argon2id de 64 Mio : hors de portée de Miri")]
    fn a_read_that_fails_on_a_later_extent_leaves_nothing_in_the_buffer() {
        use crate::write::{Body, Ext};
        use ardoise_format::NodeContent;
        let mut s = setup();
        let bu = &mut Budget::new(1 << 22);
        let data: Vec<u8> = (0..40 * 4096u32)
            .map(|i| u8::try_from(i % 251).unwrap() + 1)
            .collect();
        s.w.write_at(s.a, 0, &data, bu).unwrap();
        s.w.sync().unwrap();
        // Le lecteur : nœud validé, dernière étendue falsifiée.
        let mut node = s.w.fs.node(s.a, bu).unwrap();
        let NodeContent::Extents(list) = &mut node.content else {
            panic!("{:?}", node.content);
        };
        assert!(list.len() >= 3, "{} étendues", list.len());
        list.last_mut().unwrap().seal.as_mut().unwrap().tag[0] ^= 1;
        let mut buf = alloc::vec![0xAA; data.len()];
        let r = s.w.fs.read_content(&node, 0, &mut buf, bu);
        refused(r);
        assert!(buf.iter().all(|&b| b == 0), "clair partiel laissé");
        // L'écrivain : le fichier en attente (premier bloc réécrit), une
        // ancienne étendue falsifiée.
        s.w.write_at(s.a, 0, b"neuf", bu).unwrap();
        let Some(Body::File(f)) = s.w.dirty.get_mut(&s.a).map(|o| &mut o.body) else {
            panic!("fichier en attente");
        };
        let Some(Ext::Old(x)) = f.exts.last_mut() else {
            panic!("ancienne étendue");
        };
        x.seal.as_mut().unwrap().tag[0] ^= 1;
        let mut buf = alloc::vec![0xAA; data.len()];
        refused(s.w.read_at(s.a, 0, &mut buf, bu));
        assert!(
            buf.iter().all(|&b| b == 0),
            "clair partiel laissé (écrivain)"
        );
    }
}
