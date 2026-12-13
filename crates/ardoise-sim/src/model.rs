//! Modèle de référence de l'écriture : l'état d'un volume réduit à ce qu'il
//! doit contenir, sans blocs ni arbres. Les mêmes opérations, avec les
//! mêmes identifiants et les mêmes refus dans le même ordre, s'appliquent
//! au modèle et au cœur ; [`Model::paths`] et [`paths_of`] rendent alors la
//! même table `chemin → contenu`.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_core::{Budget, Error, MAX_BATCH_DIRS, MAX_BATCH_OPS, MAX_LIST, Op};
use ardoise_format::{
    BLOCK_SIZE_U64, DirEntry, FIRST_USER_OBJECT, MAX_DIR_ENTRIES, MAX_FILE_BLOCKS, OBJ_ROOT,
    ObjectKind, validate_name,
};

/// Ce qu'un chemin désigne.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// Fichier et son contenu.
    File(Vec<u8>),
    /// Dossier.
    Dir,
}

/// Table `chemin → contenu` (composants séparés par `/`, sans la racine).
pub type Paths = BTreeMap<Vec<u8>, Item>;

/// Objet du modèle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// Fichier.
    File(Vec<u8>),
    /// Dossier : nom → identifiant.
    Dir(BTreeMap<Vec<u8>, u64>),
}

/// État attendu d'un volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// Objets par identifiant (la racine est l'objet 2).
    pub nodes: BTreeMap<u64, Node>,
    /// Dossier parent de chaque objet.
    pub parents: BTreeMap<u64, u64>,
    /// Prochain identifiant attribué.
    pub next: u64,
    /// Domaine de quota des objets rangés hors du domaine système (0).
    pub domains: BTreeMap<u64, u32>,
}

fn public(id: u64) -> Result<(), Error> {
    if id == OBJ_ROOT || id >= FIRST_USER_OBJECT {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

impl Model {
    /// Volume vide dont le prochain identifiant est `next`.
    #[must_use]
    pub fn new(next: u64) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(OBJ_ROOT, Node::Dir(BTreeMap::new()));
        Self {
            nodes,
            parents: BTreeMap::new(),
            next,
            domains: BTreeMap::new(),
        }
    }

    /// Domaine de quota de l'objet `id`.
    #[must_use]
    pub fn domain(&self, id: u64) -> u32 {
        self.domains.get(&id).copied().unwrap_or(0)
    }

    /// Range l'objet `id` dans le domaine `domain` (comme
    /// `FsWriter::set_domain`, sur un objet vide).
    pub fn set_domain(&mut self, id: u64, domain: u32) {
        self.domains.insert(id, domain);
    }

    fn dir(&self, id: u64) -> Result<&BTreeMap<Vec<u8>, u64>, Error> {
        public(id)?;
        match self.nodes.get(&id).ok_or(Error::NotFound)? {
            Node::Dir(d) => Ok(d),
            Node::File(_) => Err(Error::NotADirectory),
        }
    }

    fn dir_mut(&mut self, id: u64) -> Result<&mut BTreeMap<Vec<u8>, u64>, Error> {
        match self.nodes.get_mut(&id).ok_or(Error::NotFound)? {
            Node::Dir(d) => Ok(d),
            Node::File(_) => Err(Error::NotADirectory),
        }
    }

    /// Identifiant de `name` dans `dir`.
    ///
    /// # Errors
    /// Comme `FsWriter::lookup`.
    pub fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        self.dir(dir)?.get(name).copied().ok_or(Error::NotFound)
    }

    fn is_dir(&self, id: u64) -> bool {
        matches!(self.nodes.get(&id), Some(Node::Dir(_)))
    }

    /// Création exclusive.
    ///
    /// # Errors
    /// Comme `FsWriter::create`.
    pub fn create(&mut self, parent: u64, name: &[u8], dir: bool) -> Result<u64, Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        let d = self.dir(parent)?;
        if d.contains_key(name) {
            return Err(Error::Exists);
        }
        if d.len() as u64 >= MAX_DIR_ENTRIES {
            return Err(Error::TooLarge);
        }
        let id = self.next;
        self.next = id.saturating_add(1);
        let node = if dir {
            Node::Dir(BTreeMap::new())
        } else {
            Node::File(Vec::new())
        };
        self.nodes.insert(id, node);
        self.parents.insert(id, parent);
        // Un objet naît dans le domaine de son dossier.
        self.domains.insert(id, self.domain(parent));
        self.dir_mut(parent)?.insert(name.to_vec(), id);
        Ok(id)
    }

    fn file_mut(&mut self, id: u64) -> Result<&mut Vec<u8>, Error> {
        public(id)?;
        match self.nodes.get_mut(&id).ok_or(Error::NotFound)? {
            Node::File(data) => Ok(data),
            Node::Dir(_) => Err(Error::NotAFile),
        }
    }

    /// Écriture à une position ; la plage avant elle se lit en zéros.
    ///
    /// # Errors
    /// Comme `FsWriter::write_at`.
    pub fn write_at(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let file = self.file_mut(id)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|e| e.div_ceil(BLOCK_SIZE_U64) <= MAX_FILE_BLOCKS)
            .and_then(|e| usize::try_from(e).ok())
            .ok_or(Error::TooLarge)?;
        if file.len() < end {
            file.resize(end, 0);
        }
        if let Some(dst) = file.get_mut(end.saturating_sub(data.len())..end) {
            dst.copy_from_slice(data);
        }
        Ok(())
    }

    /// Taille fixée ; un agrandissement se lit en zéros.
    ///
    /// # Errors
    /// Comme `FsWriter::truncate`.
    pub fn truncate(&mut self, id: u64, size: u64) -> Result<(), Error> {
        let file = self.file_mut(id)?;
        let size = Some(size)
            .filter(|s| s.div_ceil(BLOCK_SIZE_U64) <= MAX_FILE_BLOCKS)
            .and_then(|s| usize::try_from(s).ok())
            .ok_or(Error::TooLarge)?;
        file.resize(size, 0);
        Ok(())
    }

    fn drop_object(&mut self, id: u64) -> Result<(), Error> {
        if matches!(self.nodes.get(&id), Some(Node::Dir(d)) if !d.is_empty()) {
            return Err(Error::NotEmpty);
        }
        self.nodes.remove(&id);
        self.parents.remove(&id);
        Ok(())
    }

    /// Suppression d'un fichier ou d'un dossier vide.
    ///
    /// # Errors
    /// Comme `FsWriter::remove`.
    pub fn remove(&mut self, dir: u64, name: &[u8]) -> Result<(), Error> {
        let id = self.lookup(dir, name)?;
        self.drop_object(id)?;
        self.dir_mut(dir)?.remove(name);
        Ok(())
    }

    /// Renommage, remplaçant si `replace`.
    ///
    /// # Errors
    /// Comme `FsWriter::rename`.
    pub fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
    ) -> Result<(), Error> {
        validate_name(to.1).map_err(|_| Error::InvalidName)?;
        let id = self.lookup(from.0, from.1)?;
        self.dir(to.0)?;
        if from == to {
            return Ok(());
        }
        if self.is_dir(id) {
            // Un dossier ne change pas de domaine en se déplaçant.
            if self.domain(from.0) != self.domain(to.0) {
                return Err(Error::CrossDomain);
            }
            let mut cur = to.0;
            while cur != OBJ_ROOT {
                if cur == id {
                    return Err(Error::InvalidMove);
                }
                cur = self.parents.get(&cur).copied().ok_or(Error::NotFound)?;
            }
        }
        match self.lookup(to.0, to.1) {
            Ok(other) => {
                if !replace {
                    return Err(Error::Exists);
                }
                if self.is_dir(other) != self.is_dir(id) {
                    return Err(if self.is_dir(id) {
                        Error::NotADirectory
                    } else {
                        Error::NotAFile
                    });
                }
                self.drop_object(other)?;
            }
            Err(Error::NotFound) => {
                if self.dir(to.0)?.len() as u64 >= MAX_DIR_ENTRIES && from.0 != to.0 {
                    return Err(Error::TooLarge);
                }
            }
            Err(e) => return Err(e),
        }
        self.dir_mut(from.0)?.remove(from.1);
        self.dir_mut(to.0)?.insert(to.1.to_vec(), id);
        self.parents.insert(id, to.0);
        // Un fichier prend le domaine du dossier d'arrivée.
        if !self.is_dir(id) {
            self.domains.insert(id, self.domain(to.0));
        }
        Ok(())
    }

    /// Lot atomique : tout, ou rien.
    ///
    /// # Errors
    /// Comme `FsWriter::apply`.
    pub fn apply(&mut self, ops: &[Op<'_>]) -> Result<(), Error> {
        let mut dirs: Vec<u64> = Vec::new();
        for op in ops {
            match *op {
                Op::Rename {
                    from_dir, to_dir, ..
                } => dirs.extend([from_dir, to_dir]),
                Op::Remove { dir, .. } | Op::CreateDir { dir, .. } => dirs.push(dir),
                Op::Truncate { .. } => {}
            }
        }
        dirs.sort_unstable();
        dirs.dedup();
        if ops.len() > MAX_BATCH_OPS || dirs.len() > MAX_BATCH_DIRS {
            return Err(Error::BatchTooLarge);
        }
        let mut next = self.clone();
        for op in ops {
            match *op {
                Op::Rename {
                    from_dir,
                    from_name,
                    to_dir,
                    to_name,
                    replace,
                } => next.rename((from_dir, from_name), (to_dir, to_name), replace)?,
                Op::Remove { dir, name } => next.remove(dir, name)?,
                Op::CreateDir { dir, name } => {
                    next.create(dir, name, true)?;
                }
                Op::Truncate { id, size } => next.truncate(id, size)?,
            }
        }
        *self = next;
        Ok(())
    }

    /// La table `chemin → contenu` du modèle.
    #[must_use]
    pub fn paths(&self) -> Paths {
        let mut out = Paths::new();
        let mut stack = alloc::vec![(OBJ_ROOT, Vec::new())];
        while let Some((id, prefix)) = stack.pop() {
            let Some(Node::Dir(entries)) = self.nodes.get(&id) else {
                continue;
            };
            for (name, child) in entries {
                let mut path = prefix.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(name);
                match self.nodes.get(child) {
                    Some(Node::File(data)) => {
                        out.insert(path, Item::File(data.clone()));
                    }
                    Some(Node::Dir(_)) => {
                        out.insert(path.clone(), Item::Dir);
                        stack.push((*child, path));
                    }
                    None => {}
                }
            }
        }
        out
    }
}

/// Vue en lecture d'un volume : `FsWriter` (modifications en attente
/// comprises) ou `Filesystem` (génération validée).
pub trait View {
    /// Page d'un dossier après `after`.
    ///
    /// # Errors
    /// Celles du cœur.
    fn page(&self, dir: u64, after: Option<&[u8]>) -> Result<Vec<DirEntry>, Error>;
    /// Contenu entier d'un fichier.
    ///
    /// # Errors
    /// Celles du cœur.
    fn content(&self, id: u64) -> Result<Vec<u8>, Error>;
}

/// Budget de lecture d'un parcours de test.
fn budget() -> Budget {
    Budget::new(1 << 24)
}

macro_rules! view {
    ($t:ident, $bound:path) => {
        impl<D: $bound> View for ardoise_core::$t<D> {
            fn page(&self, dir: u64, after: Option<&[u8]>) -> Result<Vec<DirEntry>, Error> {
                self.list(dir, after, MAX_LIST, &mut budget())
            }
            fn content(&self, id: u64) -> Result<Vec<u8>, Error> {
                let size = self.stat(id, &mut budget())?.size;
                let mut out = alloc::vec![0u8; usize::try_from(size).map_err(|_| Error::TooLarge)?];
                let n = self.read_at(id, 0, &mut out, &mut budget())?;
                if n == out.len() {
                    Ok(out)
                } else {
                    Err(Error::Io)
                }
            }
        }
    };
}
view!(Filesystem, ardoise_core::BlockDevice);
view!(FsWriter, ardoise_core::BlockDevice);

/// La table `chemin → contenu` d'un volume, lue par son interface.
///
/// # Errors
/// Celles du cœur.
pub fn paths_of(v: &impl View) -> Result<Paths, Error> {
    let mut out = Paths::new();
    let mut stack = alloc::vec![(OBJ_ROOT, Vec::new())];
    while let Some((id, prefix)) = stack.pop() {
        let mut after: Option<Vec<u8>> = None;
        loop {
            let page = v.page(id, after.as_deref())?;
            let Some(last) = page.last() else { break };
            after = Some(last.name.clone());
            for e in &page {
                let mut path = prefix.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(&e.name);
                if e.kind == ObjectKind::Directory {
                    out.insert(path.clone(), Item::Dir);
                    stack.push((e.object, path));
                } else {
                    out.insert(path, Item::File(v.content(e.object)?));
                }
            }
        }
    }
    Ok(out)
}
