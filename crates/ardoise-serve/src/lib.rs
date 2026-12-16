//! Le service de fichiers, sans appel au noyau.
//!
//! [`Server`] sert les demandes du protocole `ardoise-proto` sur un
//! [`Volume`] : un volume Ardoise monté en écriture ([`ArdoiseVolume`]),
//! ou tout autre système de fichiers qui réalise le trait. Le processus du
//! service ne fait que recevoir un message, appeler [`Server::serve`] et
//! répondre.
//!
//! **Chaque client est tenu pour hostile et confiné.** Le noyau donne
//! l'identité de l'appelant (l'étiquette de sa poignée d'appel, qu'il ne
//! peut pas changer) ; le service lui associe un [`Grant`] : un dossier,
//! et le droit d'y écrire ou non. Tout chemin part de ce dossier et ne
//! remonte jamais (aucun `..`, aucun lien) : un client ne nomme rien hors
//! de son sous-arbre. Les poignées sont à lui seul, au plus
//! [`HANDLES_MAX`], et au plus [`CLIENTS_MAX`] clients en tiennent à la
//! fois. Un refus est sans effet.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod ardoise;
mod ext4;

use alloc::vec::Vec;

use ardoise_proto::{
    DATA_MAX, HANDLES_MAX, Handle, Kind, Metadata, NAME_MAX, OpenFlags, REPLACE_SUFFIX, Reply,
    Request, Status, Words, components, split_last,
};

pub use ardoise::{ArdoiseVolume, REQUEST_BUDGET};
pub use ext4::Ext4Volume;

/// Restes de remplacement tus pendant une seule demande de liste, au
/// plus.
pub const SWEEP_MAX: usize = 64;

/// Clients qui tiennent des poignées en même temps, au plus.
pub const CLIENTS_MAX: usize = 8;
/// Droits donnés à des appelants nommés, au plus.
pub const GRANTS_MAX: usize = 16;
/// Bit des étiquettes des poignées dérivées : le service les choisit,
/// `init` n'en donne jamais qui le portent.
pub const DERIVED: u64 = 1 << 63;
/// Poignées dérivées vivantes, au plus.
pub const DERIVED_MAX: usize = 64;
/// Poignées dérivées vivantes d'une même origine (un appelant nommé par
/// `init` et tout ce qui descend de lui), au plus : un client ne prive
/// pas les autres de dérivations.
pub const DERIVED_PER_ORIGIN: usize = 16;

/// Un système de fichiers que le service sait servir. Les objets y sont
/// désignés par un identifiant ; les noms sont ceux du protocole.
pub trait Volume {
    /// Le dossier racine.
    fn root(&self) -> u64;

    /// L'entrée `name` du dossier `dir`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::NotADirectory`]…
    fn lookup(&mut self, dir: u64, name: &[u8]) -> Result<(u64, Kind), Status>;

    /// Métadonnées de l'objet `id`.
    ///
    /// # Errors
    /// [`Status::NotFound`]…
    fn stat(&mut self, id: u64) -> Result<Metadata, Status>;

    /// Lit le fichier `id` à `offset` ; rend le nombre d'octets, moindre
    /// que `buf.len()` à la fin du fichier seulement.
    ///
    /// # Errors
    /// [`Status::NotAFile`]…
    fn read(&mut self, id: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Status>;

    /// L'entrée du dossier `dir` dont le nom suit `after` dans l'ordre des
    /// octets (vide : la première) : son nom dans `name`, sa longueur, son
    /// identifiant.
    ///
    /// # Errors
    /// [`Status::NotADirectory`]…
    fn next(
        &mut self,
        dir: u64,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<(usize, u64)>, Status>;

    /// Crée un fichier ou un dossier vide (création exclusive).
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::NoSpace`], [`Status::ReadOnly`]…
    fn create(&mut self, dir: u64, name: &[u8], kind: Kind, now: u64) -> Result<u64, Status>;

    /// Écrit `data` à `offset` dans le fichier `id`, en entier ou pas du
    /// tout.
    ///
    /// # Errors
    /// [`Status::NoSpace`], [`Status::QuotaExceeded`]…
    fn write(&mut self, id: u64, offset: u64, data: &[u8], now: u64) -> Result<(), Status>;

    /// Fixe la taille du fichier `id`.
    ///
    /// # Errors
    /// [`Status::TooLarge`], [`Status::NotAFile`]…
    fn truncate(&mut self, id: u64, size: u64, now: u64) -> Result<(), Status>;

    /// Supprime le fichier ou le dossier vide `name` de `dir`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::NotEmpty`]…
    fn remove(&mut self, dir: u64, name: &[u8], now: u64) -> Result<(), Status>;

    /// Renomme ou déplace `from` (dossier, nom) vers `to`.
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::InvalidMove`]…
    fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
        now: u64,
    ) -> Result<(), Status>;

    /// Les noms finissant par [`REPLACE_SUFFIX`] sont-ils ici ceux des
    /// remplacements en cours, que le service tait dans les listes et
    /// retire quand plus personne ne les tient ? Non pour le disque d'un
    /// autre (ext4), où un tel nom est un fichier comme un autre.
    fn sweeps_replacements(&self) -> bool {
        false
    }

    /// Écrit dans `buf` la cible du lien symbolique `id` ; rend sa
    /// longueur. Un volume sans liens n'a rien à redéfinir.
    ///
    /// # Errors
    /// [`Status::NotALink`], [`Status::TooLarge`]…
    fn read_link(&mut self, id: u64, buf: &mut [u8]) -> Result<usize, Status> {
        let _ = (id, buf);
        Err(Status::NotALink)
    }

    /// Rend durable tout ce qui précède ; rend la génération du volume.
    ///
    /// # Errors
    /// [`Status::ReadOnly`], [`Status::Io`]…
    fn sync(&mut self) -> Result<u64, Status>;
}

/// Ce qu'un client peut atteindre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    /// Le dossier dont part chacun de ses chemins.
    pub root: u64,
    /// Peut-il créer, écrire, renommer, supprimer ?
    pub write: bool,
}

/// Refus d'un droit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantError {
    /// Le chemin ne désigne pas un dossier du volume.
    Root(Status),
    /// Déjà [`GRANTS_MAX`] appelants nommés.
    Full,
}

/// Une poignée dérivée vivante.
#[derive(Clone, Copy, Debug)]
struct Derived {
    /// Son étiquette ([`DERIVED`] et un numéro jamais redonné).
    tag: u64,
    /// L'étiquette d'où elle a été dérivée.
    parent: u64,
    /// L'appelant nommé au bout de la chaîne.
    origin: u64,
    grant: Grant,
}

/// Un objet ouvert par un client.
#[derive(Clone, Copy, Debug)]
struct Open {
    /// Numéro de l'ouverture : une poignée fermée ne redevient pas valide
    /// quand sa case resservira.
    serial: u32,
    id: u64,
    kind: Kind,
    write: bool,
}

/// Les poignées d'un client. N'existe que tant qu'il en tient.
#[derive(Debug)]
struct Session {
    caller: u64,
    open: [Option<Open>; HANDLES_MAX],
}

/// Le service de fichiers d'un volume.
#[derive(Debug)]
pub struct Server<V> {
    volume: V,
    grants: Vec<(u64, Grant)>,
    others: Option<Grant>,
    sessions: Vec<Session>,
    serial: u32,
    /// Le service sait-il faire donner une poignée par le noyau ?
    deriving: bool,
    derived: Vec<Derived>,
    /// Dernier numéro de poignée dérivée donné.
    last_derived: u64,
    /// Étiquette à faire donner avec la réponse qui vient d'être rendue.
    given: Option<u64>,
    /// Étiquettes à révoquer partout.
    revoked: Vec<u64>,
}

/// Numéros d'ouverture : 24 bits, jamais 0.
const SERIAL_MASK: u32 = 0x00FF_FFFF;

impl<V: Volume> Server<V> {
    /// Service de `volume`, sans aucun client : tout appelant est refusé
    /// tant qu'un droit ne lui est pas donné.
    pub const fn new(volume: V) -> Self {
        Self {
            volume,
            grants: Vec::new(),
            others: None,
            sessions: Vec::new(),
            serial: 0,
            deriving: false,
            derived: Vec::new(),
            last_derived: 0,
            given: None,
            revoked: Vec::new(),
        }
    }

    /// Le service sait faire donner par le noyau une poignée étiquetée et
    /// en révoquer par étiquette : les clients peuvent dériver. Sans
    /// cela, une dérivation est refusée ([`Status::Unsupported`]).
    pub const fn allow_derive(&mut self) {
        self.deriving = true;
    }

    /// L'étiquette de la poignée à joindre à la réponse que [`Server::serve`]
    /// vient de rendre (une dérivation acceptée) : au service de la
    /// fabriquer (`SEND`, étiquetée ainsi) et de la donner avec la
    /// réponse ; s'il n'y parvient pas, [`Server::forget`].
    pub const fn take_given(&mut self) -> Option<u64> {
        self.given.take()
    }

    /// Une étiquette dont toutes les poignées sont à révoquer (une poignée
    /// à laquelle on a renoncé, ou qui en descend), jusqu'à `None`.
    pub fn take_revoked(&mut self) -> Option<u64> {
        self.revoked.pop()
    }

    /// Oublie la poignée dérivée `tag` (le noyau n'a pas pu la donner) et
    /// ce qui en descend ; leurs étiquettes sont à révoquer.
    pub fn forget(&mut self, tag: u64) {
        let mut gone = Vec::new();
        gone.push(tag);
        // Une passe par génération : au plus DERIVED_MAX passes.
        let mut grew = true;
        while grew {
            grew = false;
            for derived in &self.derived {
                if gone.contains(&derived.parent) && !gone.contains(&derived.tag) {
                    gone.push(derived.tag);
                    grew = true;
                }
            }
        }
        self.derived.retain(|derived| !gone.contains(&derived.tag));
        self.sessions
            .retain(|session| !gone.contains(&session.caller));
        self.revoked.extend(gone);
    }

    /// Dérive pour `caller`, qui tient `grant`, le dossier `path` de son
    /// sous-arbre.
    fn derive(
        &mut self,
        caller: u64,
        grant: Grant,
        path: &[u8],
        write: bool,
    ) -> Result<(), Status> {
        if !self.deriving {
            return Err(Status::Unsupported);
        }
        if write && !grant.write {
            return Err(Status::Denied);
        }
        let root = match walk(&mut self.volume, grant.root, path)? {
            (root, Kind::Directory) => root,
            _ => return Err(Status::NotADirectory),
        };
        let origin = self
            .derived
            .iter()
            .find(|derived| derived.tag == caller)
            .map_or(caller, |derived| derived.origin);
        let lineage = self.derived.iter().filter(|d| d.origin == origin).count();
        if self.derived.len() >= DERIVED_MAX || lineage >= DERIVED_PER_ORIGIN {
            return Err(Status::Limit);
        }
        let number = self
            .last_derived
            .checked_add(1)
            .filter(|&n| n & DERIVED == 0);
        let number = number.ok_or(Status::Limit)?;
        self.last_derived = number;
        let tag = DERIVED | number;
        self.derived.push(Derived {
            tag,
            parent: caller,
            origin,
            grant: Grant { root, write },
        });
        self.given = Some(tag);
        Ok(())
    }

    /// Le volume servi.
    pub const fn volume(&self) -> &V {
        &self.volume
    }

    /// Rend le volume.
    pub fn into_volume(self) -> V {
        self.volume
    }

    /// Le dossier `path` (depuis la racine du volume), comme droit.
    fn root_grant(&mut self, path: &[u8], write: bool) -> Result<Grant, GrantError> {
        let root = self.volume.root();
        match walk(&mut self.volume, root, path) {
            Ok((root, Kind::Directory)) => Ok(Grant { root, write }),
            Ok(_) => Err(GrantError::Root(Status::NotADirectory)),
            Err(status) => Err(GrantError::Root(status)),
        }
    }

    /// Donne à l'appelant `caller` le dossier `path` du volume, en écriture
    /// ou non. Un droit précédent est remplacé ; ses poignées restent ce
    /// qu'elles étaient.
    ///
    /// # Errors
    /// Voir [`GrantError`].
    pub fn grant(&mut self, caller: u64, path: &[u8], write: bool) -> Result<(), GrantError> {
        let grant = self.root_grant(path, write)?;
        if let Some(slot) = self.grants.iter_mut().find(|(c, _)| *c == caller) {
            slot.1 = grant;
        } else if self.grants.len() < GRANTS_MAX {
            self.grants.push((caller, grant));
        } else {
            return Err(GrantError::Full);
        }
        Ok(())
    }

    /// Donne à tout appelant sans droit propre le dossier `path`.
    ///
    /// # Errors
    /// [`GrantError::Root`].
    pub fn grant_others(&mut self, path: &[u8], write: bool) -> Result<(), GrantError> {
        self.others = Some(self.root_grant(path, write)?);
        Ok(())
    }

    fn grant_of(&self, caller: u64) -> Result<Grant, Status> {
        // Une étiquette dérivée vaut ce que le service lui a donné, ou rien
        // (jamais le droit des autres appelants).
        if caller & DERIVED != 0 {
            return self
                .derived
                .iter()
                .find(|derived| derived.tag == caller)
                .map(|derived| derived.grant)
                .ok_or(Status::Denied);
        }
        self.grants
            .iter()
            .find(|(c, _)| *c == caller)
            .map(|(_, grant)| *grant)
            .or(self.others)
            .ok_or(Status::Denied)
    }

    /// Sert une demande de l'appelant `caller` (l'étiquette que le noyau
    /// donne) à l'heure `now` : rend les mots de la réponse, ses données
    /// dans `out` et leur longueur. Ne panique ni n'échoue : toute demande
    /// a sa réponse.
    pub fn serve(
        &mut self,
        caller: u64,
        words: Words,
        data: &[u8],
        now: u64,
        out: &mut [u8; DATA_MAX],
    ) -> (Words, usize) {
        let mut scratch = [0u8; DATA_MAX];
        self.given = None;
        let reply = Request::decode(words, data)
            .and_then(|request| self.answer(caller, &request, now, &mut scratch))
            .unwrap_or_else(Reply::Refused);
        // Un nom du volume que le protocole ne sait pas dire : abîmé.
        reply
            .encode(out)
            .unwrap_or(([Status::Corrupted.code(), 0, 0, 0], 0))
    }

    fn answer<'b>(
        &mut self,
        caller: u64,
        request: &Request<'_>,
        now: u64,
        scratch: &'b mut [u8; DATA_MAX],
    ) -> Result<Reply<'b>, Status> {
        let grant = self.grant_of(caller)?;
        let writer = |allowed: bool| if allowed { Ok(()) } else { Err(Status::Denied) };
        match *request {
            Request::Open { path, flags } => self.open(caller, grant, path, flags, now),
            Request::Close { handle } => {
                let (session, slot) = self.locate(caller, handle)?;
                let emptied = self.sessions.get_mut(session).is_some_and(|s| {
                    if let Some(open) = s.open.get_mut(slot) {
                        *open = None;
                    }
                    s.open.iter().all(Option::is_none)
                });
                if emptied {
                    self.sessions.swap_remove(session);
                }
                Ok(Reply::Done)
            }
            Request::Read {
                handle,
                offset,
                len,
            } => {
                let open = self.opened(caller, handle)?;
                let buf = scratch
                    .get_mut(..usize::from(len))
                    .ok_or(Status::BadRequest)?;
                if open.kind != Kind::File {
                    return Err(Status::NotAFile);
                }
                let count = self.volume.read(open.id, offset, buf)?;
                Ok(Reply::Data(buf.get(..count).ok_or(Status::Io)?))
            }
            Request::Write {
                handle,
                offset,
                data,
            } => {
                let open = self.opened(caller, handle)?;
                writer(open.write)?;
                self.volume.write(open.id, offset, data, now)?;
                Ok(Reply::Written(
                    u16::try_from(data.len()).map_err(|_| Status::BadRequest)?,
                ))
            }
            Request::Truncate { handle, size } => {
                let open = self.opened(caller, handle)?;
                writer(open.write)?;
                self.volume.truncate(open.id, size, now)?;
                Ok(Reply::Done)
            }
            Request::List { handle, after } => {
                let open = self.opened(caller, handle)?;
                if open.kind != Kind::Directory {
                    return Err(Status::NotADirectory);
                }
                let mut name = [0u8; NAME_MAX];
                let mut last = [0u8; NAME_MAX];
                let mut skipped = None;
                // Chaque tour tait un reste de remplacement : borné, un
                // dossier qui en serait plein rend `Limit`.
                for _ in 0..SWEEP_MAX {
                    let from = match skipped {
                        Some(len) => last.get(..len).ok_or(Status::Corrupted)?,
                        None => after,
                    };
                    let Some((len, id)) = self.volume.next(open.id, from, &mut name)? else {
                        return Ok(Reply::End);
                    };
                    let found = name.get(..len).ok_or(Status::Corrupted)?;
                    let meta = self.volume.stat(id)?;
                    if !self.is_replacement(found, &meta) {
                        let kept = scratch.get_mut(..len).ok_or(Status::Corrupted)?;
                        kept.copy_from_slice(found);
                        return Ok(Reply::Entry { name: kept, meta });
                    }
                    // Plus personne ne le tient : c'est un reste, retiré
                    // (au mieux ; tu de toute façon).
                    if !self.held(id) {
                        let _ = self.volume.remove(open.id, found, now);
                    }
                    last.get_mut(..len)
                        .ok_or(Status::Corrupted)?
                        .copy_from_slice(found);
                    skipped = Some(len);
                }
                Err(Status::Limit)
            }
            Request::Stat { handle } => {
                let open = self.opened(caller, handle)?;
                Ok(Reply::Meta(self.volume.stat(open.id)?))
            }
            Request::StatPath { path } => {
                let (id, _) = walk(&mut self.volume, grant.root, path)?;
                Ok(Reply::Meta(self.volume.stat(id)?))
            }
            Request::MakeDir { path } => {
                writer(grant.write)?;
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                self.volume.create(dir, name, Kind::Directory, now)?;
                Ok(Reply::Done)
            }
            Request::Rename { from, to, replace } => {
                writer(grant.write)?;
                let from = parent(&mut self.volume, grant.root, from)?;
                let to = parent(&mut self.volume, grant.root, to)?;
                self.volume.rename(from, to, replace, now)?;
                Ok(Reply::Done)
            }
            Request::Remove { path } => {
                writer(grant.write)?;
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                self.volume.remove(dir, name, now)?;
                Ok(Reply::Done)
            }
            Request::Sync => Ok(Reply::Synced {
                generation: self.volume.sync()?,
            }),
            Request::ReadLink { path } => {
                let (id, kind) = walk(&mut self.volume, grant.root, path)?;
                if kind != Kind::Link {
                    return Err(Status::NotALink);
                }
                let count = self.volume.read_link(id, scratch)?;
                Ok(Reply::Data(scratch.get(..count).ok_or(Status::Io)?))
            }
            Request::Derive { path, write } => {
                self.derive(caller, grant, path, write)?;
                Ok(Reply::Derived)
            }
            Request::Release => {
                if caller & DERIVED == 0 {
                    return Err(Status::Denied);
                }
                self.forget(caller);
                Ok(Reply::Done)
            }
        }
    }

    fn open(
        &mut self,
        caller: u64,
        grant: Grant,
        path: &[u8],
        flags: OpenFlags,
        now: u64,
    ) -> Result<Reply<'static>, Status> {
        let write = flags.contains(OpenFlags::WRITE);
        if write && !grant.write {
            return Err(Status::Denied);
        }
        // La case d'abord : une ouverture refusée faute de case ne crée ni
        // ne vide rien.
        let (session, slot) = self.free_slot(caller)?;
        let wanted = if flags.contains(OpenFlags::DIRECTORY) {
            Kind::Directory
        } else {
            Kind::File
        };
        let id = match walk(&mut self.volume, grant.root, path) {
            Ok(_) if flags.contains(OpenFlags::EXCLUSIVE) => return Err(Status::Exists),
            Ok((_, Kind::File)) if wanted == Kind::Directory => {
                return Err(Status::NotADirectory);
            }
            Ok((_, Kind::Directory)) if wanted == Kind::File => return Err(Status::NotAFile),
            // Ni suivi ni ouvert : un lien se lit par `ReadLink`.
            Ok((_, Kind::Link | Kind::Other)) => {
                return Err(if wanted == Kind::Directory {
                    Status::NotADirectory
                } else {
                    Status::NotAFile
                });
            }
            Ok((id, _)) => {
                if flags.contains(OpenFlags::TRUNCATE) {
                    self.volume.truncate(id, 0, now)?;
                }
                id
            }
            Err(Status::NotFound) if flags.contains(OpenFlags::CREATE) => {
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                self.volume.create(dir, name, Kind::File, now)?
            }
            Err(status) => return Err(status),
        };
        let size = self.volume.stat(id)?.size;
        self.serial = self.serial.wrapping_add(1) & SERIAL_MASK;
        if self.serial == 0 {
            self.serial = 1;
        }
        let open = Open {
            serial: self.serial,
            id,
            kind: wanted,
            write,
        };
        let handle = u32::try_from(slot)
            .ok()
            .and_then(|slot| slot.checked_add(1))
            .and_then(|low| Handle::new(self.serial << 8 | low))
            .ok_or(Status::TooManyHandles)?;
        let session = match session {
            Some(index) => self.sessions.get_mut(index),
            None => {
                self.sessions.push(Session {
                    caller,
                    open: [None; HANDLES_MAX],
                });
                self.sessions.last_mut()
            }
        };
        *session
            .and_then(|s| s.open.get_mut(slot))
            .ok_or(Status::TooManyHandles)? = Some(open);
        Ok(Reply::Opened {
            handle,
            kind: wanted,
            size,
        })
    }

    /// Une case libre pour `caller` : sa session (si elle existe) et la
    /// case.
    fn free_slot(&self, caller: u64) -> Result<(Option<usize>, usize), Status> {
        match self.sessions.iter().position(|s| s.caller == caller) {
            Some(index) => self
                .sessions
                .get(index)
                .and_then(|s| s.open.iter().position(Option::is_none))
                .map(|slot| (Some(index), slot))
                .ok_or(Status::TooManyHandles),
            None if self.sessions.len() < CLIENTS_MAX => Ok((None, 0)),
            None => Err(Status::TooManyHandles),
        }
    }

    /// La session et la case de `handle`, s'il est ouvert par `caller`.
    fn locate(&self, caller: u64, handle: Handle) -> Result<(usize, usize), Status> {
        let raw = handle.raw();
        let slot = usize::try_from(raw & 0xFF)
            .ok()
            .and_then(|low| low.checked_sub(1))
            .ok_or(Status::BadHandle)?;
        let session = self
            .sessions
            .iter()
            .position(|s| s.caller == caller)
            .ok_or(Status::BadHandle)?;
        match self.sessions.get(session).and_then(|s| s.open.get(slot)) {
            Some(Some(open)) if open.serial == raw >> 8 => Ok((session, slot)),
            _ => Err(Status::BadHandle),
        }
    }

    /// `name` est-il le fichier d'à côté d'un remplacement (voir
    /// `Client::replace`), sur un volume où ce nom est réservé ?
    fn is_replacement(&self, name: &[u8], meta: &Metadata) -> bool {
        self.volume.sweeps_replacements()
            && meta.kind == Kind::File
            && name.ends_with(REPLACE_SUFFIX)
    }

    /// Un client tient-il une poignée sur l'objet `id` ?
    fn held(&self, id: u64) -> bool {
        self.sessions
            .iter()
            .any(|session| session.open.iter().flatten().any(|open| open.id == id))
    }

    fn opened(&self, caller: u64, handle: Handle) -> Result<Open, Status> {
        let (session, slot) = self.locate(caller, handle)?;
        self.sessions
            .get(session)
            .and_then(|s| s.open.get(slot))
            .copied()
            .flatten()
            .ok_or(Status::BadHandle)
    }
}

/// L'objet que `path` désigne depuis le dossier `root`.
fn walk<V: Volume>(volume: &mut V, root: u64, path: &[u8]) -> Result<(u64, Kind), Status> {
    let mut at = (root, Kind::Directory);
    for name in components(path) {
        at = volume.lookup(at.0, name)?;
    }
    if path.is_empty() {
        // Le sous-arbre lui-même : il peut avoir été supprimé.
        volume.stat(root)?;
    }
    Ok(at)
}

/// Le dossier parent de `path` et son dernier nom.
fn parent<'p, V: Volume>(
    volume: &mut V,
    root: u64,
    path: &'p [u8],
) -> Result<(u64, &'p [u8]), Status> {
    let (dir, name) = split_last(path).ok_or(Status::InvalidName)?;
    match walk(volume, root, dir)? {
        (id, Kind::Directory) => Ok((id, name)),
        _ => Err(Status::NotADirectory),
    }
}
