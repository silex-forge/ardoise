//! Un volume Ardoise monté en écriture, comme [`Volume`].

use ardoise_core::{BlockDeviceMut, Budget, Error, FsWriter};
use ardoise_format::{OBJ_ROOT, ObjectKind};
use ardoise_proto::{Kind, Metadata, NAME_MAX, Status};

use crate::Volume;

/// Blocs lus par demande, au plus : au-delà, [`Status::Limit`].
pub const REQUEST_BUDGET: u64 = 4096;

/// Un volume Ardoise servi.
#[derive(Debug)]
pub struct ArdoiseVolume<D> {
    fs: FsWriter<D>,
}

impl<D: BlockDeviceMut> ArdoiseVolume<D> {
    /// Sert le volume monté `fs`.
    pub const fn new(fs: FsWriter<D>) -> Self {
        Self { fs }
    }

    /// Le volume monté.
    pub const fn writer(&self) -> &FsWriter<D> {
        &self.fs
    }

    /// Rend le volume monté.
    pub fn into_writer(self) -> FsWriter<D> {
        self.fs
    }

    /// Applique une modification à l'heure `now`. Trop de modifications en
    /// attente : le volume est validé, puis elle est rejouée une fois.
    fn mutate<T>(
        &mut self,
        now: u64,
        mut op: impl FnMut(&mut FsWriter<D>, &mut Budget) -> Result<T, Error>,
    ) -> Result<T, Status> {
        self.fs.set_clock(now);
        match op(&mut self.fs, &mut budget()) {
            Err(Error::PendingLimit) => {
                self.fs.sync().map_err(status)?;
                op(&mut self.fs, &mut budget()).map_err(status)
            }
            other => other.map_err(status),
        }
    }
}

fn budget() -> Budget {
    Budget::new(REQUEST_BUDGET)
}

/// Le refus du protocole pour une erreur du cœur.
const fn status(error: Error) -> Status {
    match error {
        Error::Io => Status::Io,
        Error::NoValidSuperblock
        | Error::Unsupported
        | Error::Corrupted { .. }
        | Error::UnknownDomain => Status::Corrupted,
        Error::NotFound => Status::NotFound,
        Error::NotADirectory => Status::NotADirectory,
        Error::NotAFile => Status::NotAFile,
        Error::InvalidName => Status::InvalidName,
        Error::WorkLimit | Error::MemoryLimit | Error::PendingLimit | Error::BatchTooLarge => {
            Status::Limit
        }
        Error::Exists => Status::Exists,
        Error::NotEmpty => Status::NotEmpty,
        Error::NoSpace => Status::NoSpace,
        Error::QuotaExceeded => Status::QuotaExceeded,
        Error::ReadOnly => Status::ReadOnly,
        Error::CrossDomain | Error::InvalidMove => Status::InvalidMove,
        Error::TooLarge => Status::TooLarge,
    }
}

/// Le genre du protocole ; la table des domaines n'est pas un objet qu'un
/// client voit.
const fn kind(kind: ObjectKind) -> Result<Kind, Status> {
    match kind {
        ObjectKind::File => Ok(Kind::File),
        ObjectKind::Directory => Ok(Kind::Directory),
        ObjectKind::DomainTable => Err(Status::NotFound),
    }
}

/// Ardoise ne range que des fichiers et des dossiers.
const fn object(kind: Kind) -> Result<ObjectKind, Status> {
    match kind {
        Kind::File => Ok(ObjectKind::File),
        Kind::Directory => Ok(ObjectKind::Directory),
        Kind::Link | Kind::Other => Err(Status::BadRequest),
    }
}

impl<D: BlockDeviceMut> Volume for ArdoiseVolume<D> {
    fn root(&self) -> u64 {
        OBJ_ROOT
    }

    fn sweeps_replacements(&self) -> bool {
        true
    }

    fn lookup(&mut self, dir: u64, name: &[u8]) -> Result<(u64, Kind), Status> {
        let (id, found) = self.fs.lookup(dir, name, &mut budget()).map_err(status)?;
        Ok((id, kind(found)?))
    }

    fn stat(&mut self, id: u64) -> Result<Metadata, Status> {
        let stat = self.fs.stat(id, &mut budget()).map_err(status)?;
        Ok(Metadata {
            kind: kind(stat.kind)?,
            size: stat.size,
            modified: stat.modified,
        })
    }

    fn read(&mut self, id: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Status> {
        self.fs
            .read_at(id, offset, buf, &mut budget())
            .map_err(status)
    }

    fn next(
        &mut self,
        dir: u64,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<(usize, u64)>, Status> {
        let after = (!after.is_empty()).then_some(after);
        let entries = self.fs.list(dir, after, 1, &mut budget()).map_err(status)?;
        let Some(entry) = entries.first() else {
            return Ok(None);
        };
        name.get_mut(..entry.name.len())
            .ok_or(Status::Corrupted)?
            .copy_from_slice(&entry.name);
        Ok(Some((entry.name.len(), entry.object)))
    }

    fn create(&mut self, dir: u64, name: &[u8], kind: Kind, now: u64) -> Result<u64, Status> {
        let kind = object(kind)?;
        self.mutate(now, |fs, budget| fs.create(dir, name, kind, budget))
    }

    fn write(&mut self, id: u64, offset: u64, data: &[u8], now: u64) -> Result<(), Status> {
        self.mutate(now, |fs, budget| fs.write_at(id, offset, data, budget))
    }

    fn truncate(&mut self, id: u64, size: u64, now: u64) -> Result<(), Status> {
        self.mutate(now, |fs, budget| fs.truncate(id, size, budget))
    }

    fn remove(&mut self, dir: u64, name: &[u8], now: u64) -> Result<(), Status> {
        self.mutate(now, |fs, budget| fs.remove(dir, name, budget))
    }

    fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
        now: u64,
    ) -> Result<(), Status> {
        self.mutate(now, |fs, budget| fs.rename(from, to, replace, budget))
    }

    fn sync(&mut self) -> Result<u64, Status> {
        self.fs
            .sync()
            .map(|report| report.generation)
            .map_err(status)
    }
}
