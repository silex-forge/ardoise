//! Un volume Ardoise monté en écriture, comme [`Volume`].

use alloc::vec::Vec;

use ardoise_core::{Activation, BlockDeviceMut, Budget, Dir, Error, FsWriter, Secret};
use ardoise_format::{BLOCK_SIZE_U64, Domain, DomainKind, OBJ_ROOT, ObjectKind};
use ardoise_proto::{KeyState, Kind, Metadata, NAME_MAX, Old, RECOVERY_LEN, Status};

use crate::{Account, Quota, Volume};

/// Entrées lues d'un coup en parcourant un arbre à reprendre.
const PAGE: usize = 64;
/// Dossiers dont la reprise d'un arbre se souvient pour refuser celui
/// qu'elle rencontre deux fois, au plus (8 octets chacun, plus l'arbre).
const SEEN_MAX: usize = 16_384;

/// Blocs lus par demande, au plus : au-delà, [`Status::Limit`].
pub const REQUEST_BUDGET: u64 = 4096;

/// Un volume Ardoise servi.
#[derive(Debug)]
pub struct ArdoiseVolume<D> {
    fs: FsWriter<D>,
    watch: fn(Activation),
    base: fn() -> Dir,
    /// Dossiers dont une reprise d'arbre se souvient, au plus.
    seen_max: usize,
}

impl<D: BlockDeviceMut> ArdoiseVolume<D> {
    /// Sert le volume monté `fs`.
    pub const fn new(fs: FsWriter<D>) -> Self {
        Self {
            fs,
            watch: |_| {},
            base: Dir::default,
            seen_max: SEEN_MAX,
        }
    }

    /// Borne la mémoire des reprises d'arbre à `max` dossiers retenus
    /// (par défaut 16 384) : au-delà, un dossier rencontré deux fois n'est
    /// plus reconnu tout de suite, et c'est la borne des pas qui arrête un
    /// arbre qui n'en est pas un.
    #[must_use]
    pub const fn remembering(mut self, max: usize) -> Self {
        self.seen_max = max;
        self
    }

    /// L'arbre **en clair** que le volume neuf porte dès sa construction,
    /// à chaque activation (0.21.3 : `system/version` d'`ardoised`) ; par
    /// défaut, rien. `home` et les dossiers privés n'y vont pas : ils
    /// sont faits, chiffrés, par l'admission.
    #[must_use]
    pub const fn formatting_onto(mut self, base: fn() -> Dir) -> Self {
        self.base = base;
        self
    }

    /// Appelle `watch` à la fin de chaque étape d'une activation, ce
    /// qu'elle a écrit déjà vidé (0.21.2 : le service la journalise, et
    /// une construction d'essai peut s'y arrêter). `watch` ne voit aucun
    /// secret.
    #[must_use]
    pub const fn watching_activation(mut self, watch: fn(Activation)) -> Self {
        self.watch = watch;
        self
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

    fn record(&self, id: u32) -> Result<Domain, Status> {
        let index = usize::try_from(id).map_err(|_| Status::Corrupted)?;
        self.fs
            .domains()
            .get(index)
            .copied()
            .ok_or(Status::Corrupted)
    }

    /// Lève les limites du compte `id` le temps d'y reprendre des objets :
    /// une limite de `u64::MAX` dit, jusqu'à la fin, une reprise en cours.
    fn lift(&mut self, id: u32) -> Result<(), Status> {
        self.fs.set_limit(id, u64::MAX).map_err(status)?;
        self.fs.set_object_limit(id, u64::MAX).map_err(status)
    }

    /// `dir` peut-il entrer dans le compte du domaine `account` (ou d'un
    /// domaine neuf) ? Non s'il est plein, scellé et d'un autre domaine :
    /// la clé de ses noms est celle de son domaine (relecture de la 0.21.7,
    /// M2). Jugé avant de rien écrire (relecture de la 0.21.8, n2).
    fn fits(&mut self, dir: u64, account: Option<u32>) -> Result<bool, Status> {
        let b = &mut budget();
        let at = self.fs.stat(dir, b).map_err(status)?;
        let elsewhere = at.domain != account.unwrap_or(0);
        Ok(!(elsewhere && at.size != 0 && self.fs.sealed(dir, b).map_err(status)?))
    }

    /// Range `top` et tout ce qu'il contient dans le compte `id`, en
    /// profondeur, chaque dossier avant ce qu'il contient ; une validation
    /// au besoin entre deux objets (les comptes sont justes après chacun).
    fn adopt_tree(&mut self, top: u64, id: u32, now: u64) -> Result<(), Status> {
        self.mutate(now, |fs, budget| fs.move_to_domain(top, id, budget))?;
        let mut stack: Vec<(u64, Vec<u8>)> = alloc::vec![(top, Vec::new())];
        // Un objet n'a qu'un parent (le cœur le vérifie à chaque entrée
        // lue) et, sur un volume sain, qu'un nom : la reprise ne passe pas
        // par plus d'entrées qu'il n'y a d'objets. Sur une image où un
        // sous-dossier porte deux noms à chaque niveau, le travail
        // doublerait à chaque niveau (constat A3 de l'audit du 2026-12-24).
        let mut steps = self.fs.objects_bound();
        // Et un dossier n'est repris qu'une fois : nommé deux fois par son
        // parent, il est refusé à la seconde, sans attendre la borne
        // (relecture de la 0.21.7, m7 : sur une grande partition elle
        // laissait faire des millions de pas avant le refus).
        let mut seen = alloc::collections::BTreeSet::new();
        while let Some((dir, after)) = stack.pop() {
            let after = (!after.is_empty()).then_some(after);
            let page = self
                .fs
                .list(dir, after.as_deref(), PAGE, &mut budget())
                .map_err(status)?;
            let Some(last) = page.last() else {
                continue;
            };
            stack.push((dir, last.name.clone()));
            for entry in page {
                steps = steps.checked_sub(1).ok_or(Status::Corrupted)?;
                self.mutate(now, |fs, budget| {
                    fs.move_to_domain(entry.object, id, budget)
                })?;
                if entry.kind == ObjectKind::Directory {
                    // Mémoire bornée (troisième relecture, m8) : au-delà
                    // de SEEN_MAX dossiers, les suivants ne sont plus
                    // retenus, et seule la borne des pas arrête un arbre
                    // qui n'en est pas un.
                    if seen.contains(&entry.object) {
                        return Err(Status::Corrupted);
                    }
                    if seen.len() < self.seen_max {
                        seen.insert(entry.object);
                    }
                    stack.push((entry.object, Vec::new()));
                }
            }
        }
        Ok(())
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
        Error::Locked => Status::Locked,
        Error::BadSecret => Status::BadSecret,
        Error::NoEntropy => Status::NoEntropy,
        Error::Integrity { .. } => Status::Integrity,
        Error::NotEncrypted => Status::Unsupported,
        Error::Unsettled => Status::Unsettled,
    }
}

/// Ce qu'il reste de l'ancien secret, dans les mots du protocole.
const fn old(left: ardoise_core::Old) -> Old {
    match left {
        ardoise_core::Old::Erased => Old::Erased,
        ardoise_core::Old::Left => Old::Left,
        ardoise_core::Old::Unsettled => Old::Unsettled,
    }
}

/// Le genre du protocole ; la table des domaines n'est pas un objet qu'un
/// client voit.
const fn kind(kind: ObjectKind) -> Result<Kind, Status> {
    match kind {
        ObjectKind::File => Ok(Kind::File),
        ObjectKind::Directory => Ok(Kind::Directory),
        ObjectKind::DomainTable | ObjectKind::KeyTable => Err(Status::NotFound),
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

    fn objects_bound(&self) -> u64 {
        self.fs.objects_bound()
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
            created: stat.created,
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

    fn space(&mut self, dir: u64) -> Result<ardoise_proto::Space, Status> {
        let domain = self.fs.stat(dir, &mut budget()).map_err(status)?.domain;
        let record = self.record(domain)?;
        let bytes = |blocks: u64| blocks.saturating_mul(BLOCK_SIZE_U64);
        // Le système n'a ni quota ni compte de ses objets (`u64::MAX`, 0).
        let (limit, objects_limit) = if domain == 0 {
            (u64::MAX, u64::MAX)
        } else {
            (
                if record.limit == u64::MAX {
                    u64::MAX
                } else {
                    bytes(record.limit)
                },
                record.objects_limit,
            )
        };
        let sb = self.fs.committed().superblock();
        Ok(ardoise_proto::Space {
            total: bytes(sb.total_blocks),
            free: bytes(self.fs.available_blocks(domain)),
            limit,
            used: bytes(record.usage),
            objects_limit,
            objects: record.objects,
        })
    }

    fn sync(&mut self) -> Result<u64, Status> {
        self.fs
            .sync()
            .map(|report| report.generation)
            .map_err(status)
    }

    /// Un compte est un domaine de quota du cœur. Celui d'un volume d'avant
    /// (tout dans le domaine système) est fait au premier montage et tout
    /// ce que tiennent `dirs` y est repris ; une reprise coupée (limite
    /// encore levée) reprend au montage suivant.
    ///
    /// Sur un volume chiffré, un compte est **à** `owner` (le nom du client,
    /// ou `home`) et chacun de ses dossiers du haut est lié au nom de qui
    /// il sert (0.21.8, relecture de la 0.21.7, M1) : les entrées qui y
    /// mènent, dans `prive` et à la racine, ont leurs noms en clair, et
    /// s'échangeaient hors ligne.
    ///
    /// - Le propriétaire, tiré du nom ([`FsWriter::owner_id`]), est écrit
    ///   dans l'enregistrement du domaine, qui entre dans la dérivation de
    ///   sa clé : le réécrire rend le domaine illisible. Un compte trouvé à
    ///   un autre est refusé.
    /// - Le dossier est lié par son nonce ([`FsWriter::bind_names`]) : posé
    ///   tant qu'il est vide, exigé dès qu'il ne l'est plus. Le réécrire
    ///   rend ses noms illisibles.
    ///
    /// Un compte sans propriétaire (zéro) n'est accepté, non lié, que sur
    /// un volume activé avant la 0.21.8 ([`FsWriter::accounts_bound`], dit
    /// par la version de la clé maîtresse, que seul le détenteur du secret
    /// écrit) : ailleurs, c'est un compte déclassé hors ligne, refusé.
    ///
    /// Rien n'est écrit si un dossier ne peut pas entrer dans le compte
    /// (plein, scellé, dans un autre domaine : la clé de ses noms est celle
    /// de son domaine) : ni domaine neuf, ni limite levée.
    fn account(
        &mut self,
        owner: &[u8],
        dirs: &[(u64, &[u8])],
        quota: Quota,
        guard: bool,
        taken: &[u32],
        now: u64,
    ) -> Result<Account, Status> {
        self.fs.set_clock(now);
        let labels = dirs;
        let dirs: Vec<u64> = labels.iter().map(|(dir, _)| *dir).collect();
        let dirs = dirs.as_slice();
        let first = *dirs.first().ok_or(Status::BadRequest)?;
        let found = self.fs.stat(first, &mut budget()).map_err(status)?.domain;
        let owner = self.fs.owner_id(owner).map_err(status)?;
        let era = self.fs.accounts_bound().map_err(status)?;
        let reused = found != 0 && !taken.contains(&found);
        for &dir in dirs {
            if !self.fits(dir, reused.then_some(found))? {
                return Err(Status::InvalidMove);
            }
        }
        let mut lifted = true;
        let id = if reused {
            let record = self.record(found)?;
            let legacy = record.application == 0 && !era;
            if record.encrypted() && record.application != owner && !legacy {
                return Err(Status::Corrupted);
            }
            lifted = record.limit == u64::MAX;
            found
        } else {
            // Tout compte d'un volume chiffré est chiffré : le compte gardé
            // de chaque client `prive` (étape 1, 0.19.0), et le compte
            // commun de `home` et des dossiers privés des clients `partage`
            // (étape 2, 0.21.0), noms compris. Un compte déjà fait garde
            // son état : celui de `home` d'un volume 0.19 ou 0.20 reste en
            // clair (la note : reformater, pas convertir).
            let encrypted = self.key_state()? != KeyState::Clear;
            let kind = if guard {
                DomainKind::Config
            } else {
                DomainKind::User
            };
            if encrypted {
                self.fs.create_encrypted_domain(u64::MAX, 0, owner, kind)
            } else {
                self.fs.create_domain(u64::MAX, 0, 0, kind)
            }
            .map_err(status)?
        };
        for &dir in dirs {
            let inside = self.fs.stat(dir, &mut budget()).map_err(status)?.domain == id;
            if lifted || !inside {
                if !lifted {
                    self.lift(id)?;
                    lifted = true;
                }
                self.adopt_tree(dir, id, now)?;
            }
        }
        // Chaque dossier est vérifié dans le compte, sans quoi aucun droit
        // n'est donné sur lui (0.21.4). Sur un volume chiffré, il doit en
        // plus être scellé dans un domaine chiffré (relecture de la 0.21.4,
        // M1) : un `home` d'un volume 0.19 ou 0.20, ou entré non vide dans
        // son domaine, garde ses noms en clair, et ce qu'on y créerait
        // aurait le sien en clair. Le dossier du haut suffit : un dossier
        // fait dans un dossier scellé l'est, et un dossier ne change pas de
        // domaine plein ; un sous-dossier en clair ne vient que d'un arbre
        // adopté en clair, dont le haut l'est aussi.
        let encrypted = self.key_state()? != KeyState::Clear;
        for &dir in dirs {
            if self.fs.stat(dir, &mut budget()).map_err(status)?.domain != id
                || (encrypted && !self.fs.sealed(dir, &mut budget()).map_err(status)?)
            {
                return Err(Status::Corrupted);
            }
        }
        let record = self.record(id)?;
        if record.encrypted() && record.application != 0 {
            for &(dir, label) in labels {
                let b = &mut budget();
                if self.fs.names_bound(dir, label, b).map_err(status)? {
                    continue;
                }
                // Vide : rien n'y est encore scellé, il est lié maintenant.
                // Plein et lié à un autre nom (ou à aucun) : ce n'est pas
                // le dossier de ce client.
                self.fs.bind_names(dir, label, b).map_err(|e| match e {
                    Error::NotEmpty => Status::Corrupted,
                    other => status(other),
                })?;
            }
        }
        let held = self.record(id)?;
        let blocks = quota.bytes.div_ceil(BLOCK_SIZE_U64);
        // Ce qui y est reste : la limite ne descend pas sous l'usage.
        self.fs
            .set_limit(id, blocks.max(held.usage))
            .map_err(status)?;
        self.fs
            .set_object_limit(id, quota.objects.max(held.objects))
            .map_err(status)?;
        if guard {
            self.fs.guard(id).map_err(status)?;
        }
        Ok(Account {
            id,
            bytes: held.usage.saturating_mul(BLOCK_SIZE_U64),
            objects: held.objects,
            over: held.usage > blocks || held.objects > quota.objects,
        })
    }

    fn accounts_bound(&mut self) -> Result<bool, Status> {
        self.fs.accounts_bound().map_err(status)
    }

    fn enters(&mut self, first: u64, dir: u64, taken: &[u32]) -> bool {
        let Ok(found) = self.fs.stat(first, &mut budget()).map(|s| s.domain) else {
            return true;
        };
        let reused = found != 0 && !taken.contains(&found);
        // Illisible : le compte le dira.
        self.fits(dir, reused.then_some(found)).unwrap_or(true)
    }

    fn forget_pending(&mut self) -> Result<(), Status> {
        self.fs.discard().map_err(status)
    }

    fn can_seal(&mut self) -> Result<(), Status> {
        self.fs.can_seal().map_err(status)
    }

    fn key_state(&mut self) -> Result<KeyState, Status> {
        Ok(match self.fs.key_state().map_err(status)? {
            ardoise_core::KeyState::Clear => KeyState::Clear,
            ardoise_core::KeyState::Locked => KeyState::Locked,
            ardoise_core::KeyState::Unlocked => KeyState::Unlocked,
        })
    }

    /// Activer reformate : un volume déjà chiffré est refusé
    /// ([`Status::Exists`]) sans rien toucher.
    fn activate(&mut self, phrase: &[u8], now: u64) -> Result<[u8; RECOVERY_LEN], Status> {
        if self.key_state()? != KeyState::Clear {
            return Err(Status::Exists);
        }
        let (watch, base) = (self.watch, (self.base)());
        self.fs
            .reformat_encrypted_onto(phrase, now, &base, &mut |step, _| watch(step))
            .map_err(status)
    }

    fn unlock(&mut self, recovery: bool, secret: &[u8]) -> Result<(), Status> {
        let secret = if recovery {
            Secret::Recovery(secret.try_into().map_err(|_| Status::BadRequest)?)
        } else {
            Secret::Passphrase(secret)
        };
        self.fs.unlock(secret).map_err(status)
    }

    fn change_passphrase(&mut self, current: &[u8], new: &[u8]) -> Result<Old, Status> {
        self.settle()?;
        self.fs
            .change_passphrase(current, new)
            .map(old)
            .map_err(status)
    }

    fn rotate(&mut self, current: &[u8], new: &[u8]) -> Result<([u8; RECOVERY_LEN], Old), Status> {
        self.settle()?;
        self.fs
            .rotate(current, new)
            .map(|(key, left)| (key, old(left)))
            .map_err(status)
    }

    fn read_only(&self) -> bool {
        self.fs.read_only()
    }

    fn lock(&mut self) -> Result<(), Status> {
        self.settle()?;
        self.fs.lock().map_err(status)
    }
}

impl<D: BlockDeviceMut> ArdoiseVolume<D> {
    /// Valide ce qui attend : les opérations sur les clés valident seules.
    fn settle(&mut self) -> Result<(), Status> {
        if self.fs.pending() {
            self.fs.sync().map_err(status)?;
        }
        Ok(())
    }
}
