//! Un volume ext4, en lecture seule, comme [`Volume`] : l'explorateur
//! ouvre indifféremment un volume Ardoise ou ext4.

use ardoise_core::{BlockDevice, Budget};
use ardoise_ext4::{Error, Ext4, FileType, Inode, ROOT_INODE};
use ardoise_proto::{Kind, Metadata, NAME_MAX, Status, valid_name};

use crate::{REQUEST_BUDGET, Volume};

/// Un volume ext4 servi. Les identifiants sont les numéros d'inode.
///
/// Limites dites : toute modification est refusée
/// ([`Status::ReadOnly`]) ; la taille d'un dossier vaut 0 (la compter
/// demanderait de le parcourir) ; un nom qui n'est pas un nom du
/// protocole (UTF-8 invalide) n'est ni listé ni trouvé ; un lien n'est
/// jamais suivi ; lister un dossier le parcourt en entier à chaque entrée
/// (un dossier ext4 n'est pas trié), dans le budget d'une demande.
#[derive(Debug)]
pub struct Ext4Volume<D> {
    fs: Ext4<D>,
}

fn budget() -> Budget {
    Budget::new(REQUEST_BUDGET)
}

/// Le refus du protocole pour une erreur du lecteur.
const fn status(error: Error) -> Status {
    match error {
        Error::Io => Status::Io,
        Error::NotExt4 | Error::Corrupted(_) => Status::Corrupted,
        Error::Unsupported(_) | Error::NeedsRecovery => Status::Unsupported,
        Error::NotFound => Status::NotFound,
        Error::NotADirectory => Status::NotADirectory,
        Error::NotAFile => Status::NotAFile,
        Error::NotALink => Status::NotALink,
        Error::WorkLimit => Status::Limit,
        Error::TooLarge => Status::TooLarge,
    }
}

const fn kind(kind: FileType) -> Kind {
    match kind {
        FileType::Regular => Kind::File,
        FileType::Directory => Kind::Directory,
        FileType::Symlink => Kind::Link,
        FileType::Other => Kind::Other,
    }
}

impl<D: BlockDevice> Ext4Volume<D> {
    /// Sert le volume monté `fs`.
    pub const fn new(fs: Ext4<D>) -> Self {
        Self { fs }
    }

    /// Rend le périphérique.
    pub fn into_device(self) -> D {
        self.fs.into_device()
    }

    fn inode(&self, id: u64, budget: &mut Budget) -> Result<Inode, Status> {
        let ino = u32::try_from(id).map_err(|_| Status::NotFound)?;
        self.fs.inode(ino, budget).map_err(status)
    }
}

impl<D: BlockDevice> Volume for Ext4Volume<D> {
    fn root(&self) -> u64 {
        u64::from(ROOT_INODE)
    }

    fn lookup(&mut self, dir: u64, name: &[u8]) -> Result<(u64, Kind), Status> {
        let mut budget = budget();
        let dir = self.inode(dir, &mut budget)?;
        let ino = self.fs.lookup(&dir, name, &mut budget).map_err(status)?;
        let found = self.fs.inode(ino, &mut budget).map_err(status)?;
        Ok((u64::from(ino), kind(found.kind)))
    }

    fn stat(&mut self, id: u64) -> Result<Metadata, Status> {
        let inode = self.inode(id, &mut budget())?;
        let directory = inode.kind == FileType::Directory;
        Ok(Metadata {
            kind: kind(inode.kind),
            size: if directory { 0 } else { inode.size },
            // La création d'ext4 (`i_crtime`) n'est pas lue : inconnue.
            created: None,
            // Secondes d'ext4, nanosecondes du protocole ; 0 : inconnue.
            modified: match inode.mtime {
                0 => None,
                secs => Some(u64::from(secs).saturating_mul(1_000_000_000)),
            },
        })
    }

    fn read(&mut self, id: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Status> {
        let mut budget = budget();
        let inode = self.inode(id, &mut budget)?;
        self.fs
            .read_at(&inode, offset, buf, &mut budget)
            .map_err(status)
    }

    fn next(
        &mut self,
        dir: u64,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<(usize, u64)>, Status> {
        let mut budget = budget();
        let dir = self.inode(dir, &mut budget)?;
        let found = self
            .fs
            .next_after(&dir, after, &valid_name, &mut budget)
            .map_err(status)?;
        let Some((ino, found)) = found else {
            return Ok(None);
        };
        name.get_mut(..found.len())
            .ok_or(Status::Corrupted)?
            .copy_from_slice(&found);
        Ok(Some((found.len(), u64::from(ino))))
    }

    fn create(&mut self, _: u64, _: &[u8], _: Kind, _: u64) -> Result<u64, Status> {
        Err(Status::ReadOnly)
    }

    fn write(&mut self, _: u64, _: u64, _: &[u8], _: u64) -> Result<(), Status> {
        Err(Status::ReadOnly)
    }

    fn truncate(&mut self, _: u64, _: u64, _: u64) -> Result<(), Status> {
        Err(Status::ReadOnly)
    }

    fn remove(&mut self, _: u64, _: &[u8], _: u64) -> Result<(), Status> {
        Err(Status::ReadOnly)
    }

    fn rename(&mut self, _: (u64, &[u8]), _: (u64, &[u8]), _: bool, _: u64) -> Result<(), Status> {
        Err(Status::ReadOnly)
    }

    fn read_link(&mut self, id: u64, buf: &mut [u8]) -> Result<usize, Status> {
        let mut budget = budget();
        let inode = self.inode(id, &mut budget)?;
        self.fs.read_link(&inode, buf, &mut budget).map_err(status)
    }

    fn sync(&mut self) -> Result<u64, Status> {
        Err(Status::ReadOnly)
    }
}
