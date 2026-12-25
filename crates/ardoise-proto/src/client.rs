//! Le client : ce qu'un programme appelle.

use crate::wire::{Expect, Hidden, KeyState, Old, Reply, Request};
use crate::{
    COPY_MAX, DATA_MAX, Handle, Kind, Metadata, NAME_MAX, OpenFlags, PATH_MAX, RECOVERY_LEN, Space,
    Status, Words,
};

/// Ce que [`Client::replace`] ajoute au chemin pour nommer le fichier d'à
/// côté où il écrit le nouveau contenu.
pub const REPLACE_SUFFIX: &[u8] = b".~sfs";
/// Début du nom tu sous lequel le service vide un dossier supprimé par
/// [`Client::remove_tree`] (suivi de l'identifiant du dossier en
/// hexadécimal) : un nom réservé, comme le suffixe du remplacement.
pub const TREE_PREFIX: &[u8] = b".~sfs-";
/// Plus long chemin que [`Client::replace`] accepte : lui et le chemin du
/// fichier d'à côté tiennent ensemble dans les 256 octets d'un renommage.
pub const REPLACE_PATH_MAX: usize = 125;

/// Le transport d'un client : un appel au service, et sa réponse.
///
/// Sur Basalte, c'est `call` sur la poignée d'appel que le manifeste donne
/// (`endpoint:<service>`), avec l'étiquette [`crate::LABEL`], les données
/// dans le tampon de messages du fil. Sur l'hôte, c'est un faux.
pub trait Link {
    /// Échec du transport.
    type Error;

    /// Envoie `words` et `data` (au plus 256 octets), attend la réponse :
    /// rend ses mots et écrit ses données dans `reply`, dont il rend la
    /// longueur.
    ///
    /// # Errors
    /// L'appel n'a pas abouti : service mort, poignée refusée.
    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), Self::Error>;

    /// Comme [`Link::call`], la réponse pouvant porter une poignée du
    /// noyau (une seule, celle d'une dérivation) : le transport l'accepte
    /// et la rend. Un transport qui n'en reçoit jamais garde ce défaut.
    ///
    /// # Errors
    /// Comme [`Link::call`].
    fn call_taking(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize, Option<u64>), Self::Error> {
        self.call(words, data, reply)
            .map(|(words, len)| (words, len, None))
    }

    /// Ferme une poignée reçue que le client ne garde pas (une réponse
    /// hostile qui en porte une sans raison).
    fn discard(&mut self, handle: u64) {
        let _ = handle;
    }
}

/// Échec d'une opération du client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// Le transport a échoué : rien ne dit si la demande a eu un effet.
    Link(E),
    /// Le service a refusé : la demande est sans effet.
    Refused(Status),
    /// La réponse n'est pas celle du protocole : le service est défaillant
    /// ou hostile, rien n'en est rendu.
    Malformed,
    /// La demande ne s'écrit pas dans un message (chemin invalide ou trop
    /// long, décalage au-delà de 64 bits) : elle n'est pas partie.
    Unsendable,
}

/// Un objet ouvert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    /// Poignée, à fermer.
    pub handle: Handle,
    /// Genre : celui que les drapeaux demandaient.
    pub kind: Kind,
    /// Octets (fichier) ou entrées (dossier) à l'ouverture.
    pub size: u64,
}

/// Une entrée de dossier ; son nom est dans le tampon donné à
/// [`Client::next_entry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Longueur du nom, 1 à 255.
    pub len: usize,
    /// Métadonnées.
    pub meta: Metadata,
}

/// Un fichier en cours d'écriture sous un nom d'à côté ([`Client::stage`]) :
/// invisible sous son nom final tant qu'il n'est pas installé
/// ([`Client::install`]) ou abandonné ([`Client::abandon`]).
#[derive(Debug, PartialEq, Eq)]
pub struct Staged {
    /// Poignée du fichier d'à côté, ouvert en écriture : y écrire par
    /// [`Client::write`] à tout décalage, le tailler, y copier.
    pub handle: Handle,
    /// Chemin final puis suffixe, accolés.
    path: [u8; PATH_MAX],
    /// Longueur du chemin final.
    len: usize,
}

impl Staged {
    /// Le chemin final.
    #[must_use]
    pub fn path(&self) -> &[u8] {
        self.path.get(..self.len).unwrap_or_default()
    }

    /// Le chemin du fichier d'à côté.
    #[must_use]
    pub fn temp(&self) -> &[u8] {
        self.path
            .get(..self.len.saturating_add(REPLACE_SUFFIX.len()))
            .unwrap_or_default()
    }
}

/// Client du service de fichiers. Aucune allocation : deux tampons d'un
/// message.
#[derive(Debug)]
pub struct Client<L> {
    link: L,
    /// Données de la demande.
    out: [u8; DATA_MAX],
    /// Données de la réponse.
    inp: [u8; DATA_MAX],
}

impl<L: Link> Client<L> {
    /// Client au-dessus de `link`.
    pub const fn new(link: L) -> Self {
        Self {
            link,
            out: [0; DATA_MAX],
            inp: [0; DATA_MAX],
        }
    }

    /// Le transport.
    pub const fn link_mut(&mut self) -> &mut L {
        &mut self.link
    }

    /// Envoie `request` ; rend la réponse de la forme attendue.
    fn exchange(&mut self, request: &Request<'_>) -> Result<Reply<'_>, Error<L::Error>> {
        let (words, len) = request.encode(&mut self.out).ok_or(Error::Unsendable)?;
        let data = self.out.get(..len).ok_or(Error::Unsendable)?;
        let (words, len) = self
            .link
            .call(words, data, &mut self.inp)
            .map_err(Error::Link)?;
        let data = self.inp.get(..len).ok_or(Error::Malformed)?;
        match Reply::decode(request.expect(), words, data).ok_or(Error::Malformed)? {
            Reply::Refused(status) => Err(Error::Refused(status)),
            reply => Ok(reply),
        }
    }

    /// Envoie une demande sans résultat.
    fn perform(&mut self, request: &Request<'_>) -> Result<(), Error<L::Error>> {
        match self.exchange(request)? {
            Reply::Done => Ok(()),
            _ => Err(Error::Malformed),
        }
    }

    /// Ouvre `path` selon `flags`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::Exists`], [`Status::NotAFile`],
    /// [`Status::NotADirectory`], [`Status::Denied`],
    /// [`Status::TooManyHandles`]…
    pub fn open(&mut self, path: &[u8], flags: OpenFlags) -> Result<Opened, Error<L::Error>> {
        let wanted = if flags.contains(OpenFlags::DIRECTORY) {
            Kind::Directory
        } else {
            Kind::File
        };
        match self.exchange(&Request::Open { path, flags })? {
            Reply::Opened { handle, kind, size } if kind == wanted => {
                Ok(Opened { handle, kind, size })
            }
            _ => Err(Error::Malformed),
        }
    }

    /// Ferme `handle`.
    ///
    /// # Errors
    /// [`Status::BadHandle`].
    pub fn close(&mut self, handle: Handle) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Close { handle })
    }

    /// Lit le fichier `handle` à `offset` dans `buf`, par messages d'au
    /// plus 256 octets ; rend le nombre d'octets lus, moindre que
    /// `buf.len()` à la fin du fichier seulement.
    ///
    /// # Errors
    /// [`Status::BadHandle`], [`Status::NotAFile`], [`Status::Corrupted`]…
    pub fn read(
        &mut self,
        handle: Handle,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Error<L::Error>> {
        let mut done = 0usize;
        for chunk in buf.chunks_mut(DATA_MAX) {
            let at = u64::try_from(done)
                .ok()
                .and_then(|done| offset.checked_add(done))
                .ok_or(Error::Unsendable)?;
            let len = u16::try_from(chunk.len()).map_err(|_| Error::Unsendable)?;
            let request = Request::Read {
                handle,
                offset: at,
                len,
            };
            let Reply::Data(data) = self.exchange(&request)? else {
                return Err(Error::Malformed);
            };
            // Jamais plus que demandé.
            chunk
                .get_mut(..data.len())
                .ok_or(Error::Malformed)?
                .copy_from_slice(data);
            done = done.saturating_add(data.len());
            if data.len() < chunk.len() {
                break;
            }
        }
        Ok(done)
    }

    /// Écrit `data` dans le fichier `handle` à `offset`, par messages d'au
    /// plus 256 octets. Un refus en cours de route laisse écrits les
    /// messages précédents.
    ///
    /// # Errors
    /// [`Status::Denied`], [`Status::NoSpace`], [`Status::QuotaExceeded`]…
    pub fn write(
        &mut self,
        handle: Handle,
        offset: u64,
        data: &[u8],
    ) -> Result<(), Error<L::Error>> {
        let mut done = 0usize;
        for chunk in data.chunks(DATA_MAX) {
            let at = u64::try_from(done)
                .ok()
                .and_then(|done| offset.checked_add(done))
                .ok_or(Error::Unsendable)?;
            let request = Request::Write {
                handle,
                offset: at,
                data: chunk,
            };
            match self.exchange(&request)? {
                Reply::Written(count) if usize::from(count) == chunk.len() => {}
                _ => return Err(Error::Malformed),
            }
            done = done.saturating_add(chunk.len());
        }
        Ok(())
    }

    /// Fixe la taille du fichier `handle`.
    ///
    /// # Errors
    /// [`Status::Denied`], [`Status::TooLarge`]…
    pub fn truncate(&mut self, handle: Handle, size: u64) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Truncate { handle, size })
    }

    /// L'entrée du dossier `dir` qui suit `after` (vide : la première),
    /// son nom écrit dans `name` ; `None` après la dernière. En repassant
    /// le nom reçu, un parcours rend chaque entrée une fois.
    ///
    /// L'ordre est celui des octets du nom dans un dossier en clair ; dans
    /// un dossier aux noms chiffrés (0.21.0), celui de leur hachage à clé,
    /// stable tant que la clé ne tourne pas. Le client ne vérifie donc plus
    /// que les noms croissent, seulement qu'un nom rendu n'est ni vide ni
    /// celui donné ; trier pour l'affichage revient à l'appelant, et un
    /// parcours qui se méfie du service s'arrête au nombre d'entrées du
    /// dossier (sa taille), avec une marge pour les ajouts concurrents.
    ///
    /// # Errors
    /// [`Status::BadHandle`], [`Status::NotADirectory`]…
    pub fn next_entry(
        &mut self,
        dir: Handle,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<Entry>, Error<L::Error>> {
        let request = Request::List {
            handle: dir,
            after,
            dated: true,
        };
        match self.exchange(&request)? {
            Reply::End => Ok(None),
            Reply::DatedEntry { name: found, meta } if !found.is_empty() && found != after => {
                name.get_mut(..found.len())
                    .ok_or(Error::Malformed)?
                    .copy_from_slice(found);
                Ok(Some(Entry {
                    len: found.len(),
                    meta,
                }))
            }
            _ => Err(Error::Malformed),
        }
    }

    /// Métadonnées de l'objet ouvert `handle`, dates comprises (un
    /// service d'avant 0.20.0 refuse : [`Status::BadRequest`]).
    ///
    /// # Errors
    /// [`Status::BadHandle`], [`Status::NotFound`] s'il a été supprimé…
    pub fn stat(&mut self, handle: Handle) -> Result<Metadata, Error<L::Error>> {
        match self.exchange(&Request::Stat {
            handle,
            dated: true,
        })? {
            Reply::DatedMeta(meta) => Ok(meta),
            _ => Err(Error::Malformed),
        }
    }

    /// Métadonnées de l'objet nommé `path`, dates comprises.
    ///
    /// # Errors
    /// [`Status::NotFound`]…
    pub fn stat_path(&mut self, path: &[u8]) -> Result<Metadata, Error<L::Error>> {
        match self.exchange(&Request::StatPath { path, dated: true })? {
            Reply::DatedMeta(meta) => Ok(meta),
            _ => Err(Error::Malformed),
        }
    }

    /// L'espace du volume vu par ce client : taille, place, quota.
    ///
    /// # Errors
    /// [`Status::BadRequest`] d'un service d'avant 0.20.0…
    pub fn space(&mut self) -> Result<Space, Error<L::Error>> {
        match self.exchange(&Request::Space)? {
            Reply::Space(space) if space.free <= space.total => Ok(space),
            _ => Err(Error::Malformed),
        }
    }

    /// Copie, côté service, jusqu'à [`COPY_MAX`] octets du fichier `from`
    /// (à `from_offset`) dans le fichier `to` ouvert en écriture (à
    /// `to_offset`), sans que les octets passent par le client ; rend les
    /// octets copiés, moins que `len` quand la source est finie. Une
    /// grande copie est une suite d'appels : le client compte l'avancement
    /// et s'arrête quand il veut (annuler).
    ///
    /// # Errors
    /// [`Status::Denied`] (`to` en lecture), [`Status::QuotaExceeded`],
    /// [`Status::NoSpace`], [`Status::BadRequest`] (même fichier, plages
    /// qui se chevauchent)… Un refus laisse écrit ce que les appels
    /// précédents ont copié ; celui-ci est sans effet.
    pub fn copy_range(
        &mut self,
        from: Handle,
        from_offset: u64,
        to: Handle,
        to_offset: u64,
        len: u32,
    ) -> Result<u32, Error<L::Error>> {
        let request = Request::Copy {
            from,
            from_offset,
            to,
            to_offset,
            len: len.min(COPY_MAX),
        };
        match self.exchange(&request)? {
            Reply::Copied(count) if count <= len => Ok(count),
            _ => Err(Error::Malformed),
        }
    }

    /// Commence l'écriture de `path` sous un nom d'à côté (`path` suivi de
    /// [`REPLACE_SUFFIX`]) : un fichier vide, ouvert en écriture, que les
    /// listes taisent. Rien n'apparaît sous `path` avant
    /// [`Client::install`] : une copie interrompue, un client ou un service
    /// tué, une coupure de courant ne laissent jamais un fichier à moitié
    /// écrit sous son nom final. Un reste d'une écriture morte en route est
    /// repris (vidé) ; un reste que plus personne ne tient est retiré par
    /// le service au prochain listage de son dossier.
    ///
    /// # Errors
    /// [`Error::Unsendable`] si `path` est vide ou fait plus de
    /// [`REPLACE_PATH_MAX`] octets ; [`Status::NotFound`] (dossier absent),
    /// [`Status::Denied`]…
    pub fn stage(&mut self, path: &[u8]) -> Result<Staged, Error<L::Error>> {
        if path.is_empty() || path.len() > REPLACE_PATH_MAX {
            return Err(Error::Unsendable);
        }
        let mut staged = Staged {
            handle: Handle::new(1).ok_or(Error::Unsendable)?,
            path: [0; PATH_MAX],
            len: path.len(),
        };
        let end = path.len().saturating_add(REPLACE_SUFFIX.len());
        let (head, tail) = staged
            .path
            .get_mut(..end)
            .ok_or(Error::Unsendable)?
            .split_at_mut(path.len());
        head.copy_from_slice(path);
        tail.copy_from_slice(REPLACE_SUFFIX);
        let fresh = OpenFlags::WRITE
            .union(OpenFlags::CREATE)
            .union(OpenFlags::EXCLUSIVE);
        let opened = match self.open(staged.temp(), fresh) {
            // Reste d'une écriture morte en route : repris.
            Err(Error::Refused(Status::Exists)) => {
                self.remove(staged.temp())?;
                self.open(staged.temp(), fresh)?
            }
            other => other?,
        };
        staged.handle = opened.handle;
        Ok(staged)
    }

    /// Installe `staged` sous son nom final, d'un renommage atomique ;
    /// avec `replace`, un fichier qui porte déjà ce nom est remplacé (sinon
    /// [`Status::Exists`]). Fait, la poignée est fermée. Refusé, rien n'a
    /// changé : `staged` reste ouvert, à réessayer ou à abandonner.
    /// Rien n'est validé ici : [`Client::sync`] rend durable.
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::NotAFile`]…
    pub fn install(&mut self, staged: &Staged, replace: bool) -> Result<(), Error<L::Error>> {
        // Renommé avant d'être fermé : tant qu'il porte son nom d'à côté,
        // le fichier est tenu par une poignée, et le service ne le prend
        // pas pour un reste.
        self.rename(staged.temp(), staged.path(), replace)?;
        // Au mieux : une fermeture refusée ne défait pas l'installation.
        let _ = self.close(staged.handle);
        Ok(())
    }

    /// Abandonne `staged` : fermé et retiré, au mieux (si le transport est
    /// mort, le service le retirera seul).
    pub fn abandon(&mut self, staged: Staged) {
        let _ = self.close(staged.handle);
        let _ = self.remove(staged.temp());
    }

    /// Crée le dossier `path`.
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::NotFound`] (parent absent)…
    pub fn make_dir(&mut self, path: &[u8]) -> Result<(), Error<L::Error>> {
        self.perform(&Request::MakeDir { path })
    }

    /// Renomme ou déplace `from` vers `to` ; avec `replace`, une cible de
    /// même genre est remplacée.
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::InvalidMove`]…
    pub fn rename(&mut self, from: &[u8], to: &[u8], replace: bool) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Rename { from, to, replace })
    }

    /// Remplace d'un coup le contenu du fichier `path` par `data`, ou le
    /// crée : le nom désigne l'ancien contenu jusqu'à ce que le nouveau soit
    /// écrit en entier, puis le nouveau. Jamais un fichier vide ou à moitié
    /// écrit, quoi qu'il arrive en route (volume plein, service tué, client
    /// tué).
    ///
    /// Le nouveau contenu est écrit dans un fichier d'à côté, `path` suivi
    /// de [`REPLACE_SUFFIX`], que le service renomme ensuite par-dessus
    /// `path`. Après un refus, ce fichier est retiré ; si le transport
    /// meurt, il reste : le service le tait dans les listes et le retire
    /// dès que plus personne ne le tient, et le prochain remplacement du
    /// même fichier le reprend. Les noms qui finissent par
    /// [`REPLACE_SUFFIX`] sont réservés à cet usage. Rien n'est validé
    /// ici : [`Client::sync`] rend durable.
    ///
    /// Deux clients qui remplacent le **même** fichier au même moment ne
    /// sont pas départagés (l'un peut échouer, ou installer le contenu de
    /// l'autre).
    ///
    /// # Errors
    /// [`Error::Unsendable`] si `path` est vide ou fait plus de
    /// [`REPLACE_PATH_MAX`] octets (les deux chemins du renommage tiennent
    /// dans un message) ; sinon l'erreur de l'étape qui a échoué, l'ancien
    /// contenu étant intact.
    pub fn replace(&mut self, path: &[u8], data: &[u8]) -> Result<(), Error<L::Error>> {
        let staged = self.stage(path)?;
        match self
            .write(staged.handle, 0, data)
            .and_then(|()| self.install(&staged, true))
        {
            Ok(()) => Ok(()),
            Err(e) => {
                self.abandon(staged);
                Err(e)
            }
        }
    }

    /// Supprime le fichier ou le dossier vide `path`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::NotEmpty`]…
    pub fn remove(&mut self, path: &[u8]) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Remove { path })
    }

    /// Supprime `path` et tout ce qu'il contient (0.21.0) : pour les autres
    /// clients, l'arbre disparaît d'un coup (renommé sous un nom tu, dans
    /// la même génération), puis le service le vide par morceaux. Une
    /// coupure en route laisse un reste tu, que le service finit de vider
    /// au prochain listage du dossier. Un fichier est simplement supprimé.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::Locked`]…
    pub fn remove_tree(&mut self, path: &[u8]) -> Result<(), Error<L::Error>> {
        self.perform(&Request::RemoveTree { path })
    }

    /// Numéro de version du dossier ouvert `dir` (0.21.0) : il change dès
    /// qu'une de ses entrées est créée, retirée, renommée ou écrite. Un
    /// explorateur le demande à intervalles et ne relit le dossier que s'il
    /// a changé. Le numéro n'a pas d'autre sens : il ne se compare qu'à
    /// lui-même, et peut changer sans modification (service redémarré).
    ///
    /// # Errors
    /// [`Status::NotADirectory`], [`Status::BadHandle`]…
    pub fn version(&mut self, dir: Handle) -> Result<u64, Error<L::Error>> {
        match self.exchange(&Request::Version { handle: dir })? {
            Reply::Version(v) => Ok(v),
            _ => Err(Error::Malformed),
        }
    }

    /// Écrit dans `buf` la cible du lien symbolique `path` ; rend sa
    /// longueur. La cible est une donnée : rien ne la suit.
    ///
    /// # Errors
    /// [`Status::NotALink`], [`Status::TooLarge`] au-delà de 256 octets…
    pub fn read_link(
        &mut self,
        path: &[u8],
        buf: &mut [u8; DATA_MAX],
    ) -> Result<usize, Error<L::Error>> {
        let Reply::Data(target) = self.exchange(&Request::ReadLink { path })? else {
            return Err(Error::Malformed);
        };
        let len = target.len();
        buf.get_mut(..len)
            .ok_or(Error::Malformed)?
            .copy_from_slice(target);
        Ok(len)
    }

    /// Une poignée d'accès neuve au dossier `path` de son sous-arbre, en
    /// écriture si `write` : la poignée du noyau, à transmettre (un enfant,
    /// un espace de noms). Elle ne voit que ce dossier et ce qu'il
    /// contient ; jamais plus que celle d'où elle vient.
    ///
    /// # Errors
    /// [`Status::Denied`] (écriture demandée sans l'avoir),
    /// [`Status::NotADirectory`], [`Status::NotFound`], [`Status::Limit`]
    /// (trop de poignées dérivées), [`Status::Unsupported`]…
    pub fn derive(&mut self, path: &[u8], write: bool) -> Result<u64, Error<L::Error>> {
        self.take_handle(&Request::Derive { path, write })
    }

    /// Une poignée d'accès neuve à son **dossier privé** (0.17.0) : celui
    /// que le service associe à ce client, que nul autre n'atteint, en
    /// écriture si `write`. À ouvrir par un second client sur cette
    /// poignée ; elle se transmet comme une poignée dérivée.
    ///
    /// # Errors
    /// [`Status::Denied`] (pas de dossier privé : service sans table des
    /// clients, poignée dérivée), [`Status::Limit`], [`Status::Unsupported`]
    /// (service qui ne sait pas donner de poignée) ; un service d'avant
    /// 0.17.0 rend [`Status::BadRequest`].
    pub fn private(&mut self, write: bool) -> Result<u64, Error<L::Error>> {
        self.take_handle(&Request::Private { write })
    }

    /// Envoie une demande dont la réponse porte une poignée du noyau ; la
    /// rend. Toute poignée jointe à une réponse qui n'en annonce pas, ou à
    /// un refus, est rendue au transport pour être fermée.
    fn take_handle(&mut self, request: &Request<'_>) -> Result<u64, Error<L::Error>> {
        let (words, len) = request.encode(&mut self.out).ok_or(Error::Unsendable)?;
        let data = self.out.get(..len).ok_or(Error::Unsendable)?;
        let (words, len, given) = self
            .link
            .call_taking(words, data, &mut self.inp)
            .map_err(Error::Link)?;
        let reply = self
            .inp
            .get(..len)
            .and_then(|data| Reply::decode(Expect::Derived, words, data));
        match (reply, given) {
            (Some(Reply::Derived), Some(handle)) => Ok(handle),
            (reply, given) => {
                if let Some(handle) = given {
                    self.link.discard(handle);
                }
                match reply {
                    Some(Reply::Refused(status)) => Err(Error::Refused(status)),
                    _ => Err(Error::Malformed),
                }
            }
        }
    }

    /// Renonce à la poignée dérivée par laquelle ce client parle : elle,
    /// ses copies et ce qui en est dérivé cessent de servir.
    ///
    /// # Errors
    /// [`Status::Denied`] pour une poignée qui n'est pas dérivée.
    pub fn release(&mut self) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Release)
    }

    /// Valide tout ce qui précède ; rend la génération du volume.
    ///
    /// # Errors
    /// [`Status::ReadOnly`], [`Status::Io`], [`Status::NoSpace`]…
    pub fn sync(&mut self) -> Result<u64, Error<L::Error>> {
        match self.exchange(&Request::Sync)? {
            Reply::Synced { generation } => Ok(generation),
            _ => Err(Error::Malformed),
        }
    }

    /// L'état du chiffrement du volume (0.19.0).
    ///
    /// # Errors
    /// [`Status::Denied`] (réservé au client des clés)…
    pub fn key_state(&mut self) -> Result<KeyState, Error<L::Error>> {
        match self.exchange(&Request::KeyState)? {
            Reply::Data(&[code]) => KeyState::from_code(code).ok_or(Error::Malformed),
            _ => Err(Error::Malformed),
        }
    }

    /// Reformate le volume en volume neuf et chiffré sous `phrase` ; rend
    /// la clé de secours, à montrer une fois et à ne garder nulle part sur
    /// la machine.
    ///
    /// # Errors
    /// [`Status::Denied`], [`Status::Exists`] (déjà chiffré),
    /// [`Status::NoEntropy`], [`Status::BadRequest`] (phrase vide ou trop
    /// longue)…
    pub fn activate(&mut self, phrase: &[u8]) -> Result<[u8; RECOVERY_LEN], Error<L::Error>> {
        let request = Request::Activate {
            phrase: Hidden(phrase),
        };
        self.secret(|c| c.recovery(&request))
    }

    /// Déverrouille le volume par la phrase, ou par la clé de secours si
    /// `recovery`.
    ///
    /// # Errors
    /// [`Status::BadSecret`], [`Status::Denied`]…
    pub fn unlock(&mut self, recovery: bool, secret: &[u8]) -> Result<(), Error<L::Error>> {
        let request = Request::Unlock {
            recovery,
            secret: Hidden(secret),
        };
        self.secret(|c| c.perform(&request))
    }

    /// Change la phrase ; rend ce qu'il reste de l'ancienne sur le
    /// périphérique ([`Old::Left`] : à dire à l'utilisateur).
    ///
    /// # Errors
    /// [`Status::BadSecret`] (`current` n'ouvre rien), [`Status::Denied`],
    /// [`Status::Io`] (rien n'a changé : l'ancienne phrase ouvre encore),
    /// [`Status::Unsettled`] (l'une ou l'autre ouvrira : garder les deux)…
    pub fn change_passphrase(
        &mut self,
        current: &[u8],
        new: &[u8],
    ) -> Result<Old, Error<L::Error>> {
        let request = Request::ChangePassphrase {
            current: Hidden(current),
            new: Hidden(new),
        };
        self.secret(|c| match c.exchange(&request)? {
            Reply::Rekeyed(old) => Ok(old),
            _ => Err(Error::Malformed),
        })
    }

    /// Tourne la clé maîtresse ; rend la clé de secours neuve et ce qu'il
    /// reste de l'ancien secret sur le périphérique : [`Old::Left`], à
    /// dire à l'utilisateur ; [`Old::Unsettled`], **pas une réussite** —
    /// l'une ou l'autre phrase, l'une ou l'autre clé de secours ouvrira au
    /// démarrage suivant, garder les quatre.
    ///
    /// # Errors
    /// [`Status::BadSecret`], [`Status::Limit`], [`Status::NoSpace`],
    /// [`Status::Io`] (rien n'a changé)…
    pub fn rotate(
        &mut self,
        current: &[u8],
        new: &[u8],
    ) -> Result<([u8; RECOVERY_LEN], Old), Error<L::Error>> {
        let request = Request::Rotate {
            current: Hidden(current),
            new: Hidden(new),
        };
        self.secret(|c| {
            let Reply::NewKey {
                key: Hidden(key),
                old,
            } = c.exchange(&request)?
            else {
                return Err(Error::Malformed);
            };
            let key = <[u8; RECOVERY_LEN]>::try_from(key).map_err(|_| Error::Malformed)?;
            Ok((key, old))
        })
    }

    /// Reverrouille le volume.
    ///
    /// # Errors
    /// [`Status::NotEmpty`] (des écritures attendent), [`Status::Denied`]…
    pub fn lock(&mut self) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Lock)
    }

    /// Efface les tampons d'envoi et de réception. Les demandes qui
    /// portent ou rapportent un secret le font d'elles-mêmes ; l'appelant
    /// peut le faire après toute autre demande. Les tampons sont de taille
    /// fixe (`DATA_MAX`), jamais réalloués : aucune ancienne zone n'est
    /// libérée sans effacement.
    pub fn wipe_buffers(&mut self) {
        crate::wipe(&mut self.out);
        crate::wipe(&mut self.inp);
    }

    /// Fait une demande à secret, puis efface les deux tampons quoi
    /// qu'elle rende : succès, refus, réponse mal formée ou tronquée,
    /// transport en échec (relecture de Silex 0.45.0, M1). Le résultat
    /// est copié hors des tampons avant l'effacement.
    fn secret<T>(
        &mut self,
        ask: impl FnOnce(&mut Self) -> Result<T, Error<L::Error>>,
    ) -> Result<T, Error<L::Error>> {
        let result = ask(self);
        self.wipe_buffers();
        result
    }

    fn recovery(&mut self, request: &Request<'_>) -> Result<[u8; RECOVERY_LEN], Error<L::Error>> {
        let Reply::Data(key) = self.exchange(request)? else {
            return Err(Error::Malformed);
        };
        <[u8; RECOVERY_LEN]>::try_from(key).map_err(|_| Error::Malformed)
    }
}

#[cfg(test)]
mod tests {
    //! Relecture de Silex 0.45.0, M1 : après une demande à secret, réussie
    //! ou refusée, les tampons du client ne tiennent plus rien du secret.
    #![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use crate::{RECOVERY_LEN, Status};

    /// Le motif de chaque secret : distinctif, jamais nul.
    const PHRASE: &[u8] = b"phrase-tres-secrete-0451";
    const NEW: &[u8] = b"autre-phrase-secrete-0452";
    const KEY: [u8; RECOVERY_LEN] = [0xA5; RECOVERY_LEN];

    /// Ce que le faux service répond.
    #[derive(Clone, Copy)]
    enum Answer {
        /// La réponse attendue (fait, ou la clé de secours).
        Good,
        /// Un refus.
        Refused,
        /// La clé de secours, tronquée d'un octet.
        Truncated,
        /// L'appel échoue (service mort).
        Dead,
    }

    /// Un service qui renvoie le secret reçu dans sa réponse (le pire cas :
    /// la réponse aussi le tient), puis répond selon `answer`.
    struct Fake(Answer);

    impl Link for Fake {
        type Error = ();

        fn call(
            &mut self,
            _words: Words,
            data: &[u8],
            reply: &mut [u8; DATA_MAX],
        ) -> Result<(Words, usize), ()> {
            reply[..data.len()].copy_from_slice(data);
            match self.0 {
                Answer::Dead => Err(()),
                Answer::Refused => Ok(([Status::BadSecret.code(), 0, 0, 0], 0)),
                Answer::Good | Answer::Truncated => {
                    let len = if matches!(self.0, Answer::Truncated) {
                        RECOVERY_LEN - 1
                    } else {
                        RECOVERY_LEN
                    };
                    reply[..RECOVERY_LEN].copy_from_slice(&KEY);
                    Ok(Reply::Data(&KEY[..len])
                        .encode(&mut [0; DATA_MAX])
                        .map_or(([0; 4], 0), |(words, _)| (words, len)))
                }
            }
        }
    }

    fn holds(buf: &[u8], secret: &[u8]) -> bool {
        buf.windows(8).any(|w| secret.windows(8).any(|s| s == w))
    }

    /// Les tampons après `ask`, pour chaque réponse possible.
    fn after(ask: impl Fn(&mut Client<Fake>)) {
        for answer in [
            Answer::Good,
            Answer::Refused,
            Answer::Truncated,
            Answer::Dead,
        ] {
            let mut client = Client::new(Fake(answer));
            // Le service renvoie le secret même pour `Done` : la réponse
            // `Good` d'une demande sans données est alors mal formée.
            ask(&mut client);
            for (name, buf) in [("envoi", &client.out), ("réception", &client.inp)] {
                for secret in [PHRASE, NEW, &KEY] {
                    assert!(!holds(buf, secret), "{name} garde un secret");
                }
                assert!(buf.iter().all(|&b| b == 0), "{name} non effacé");
            }
        }
    }

    #[test]
    fn unlock_leaves_no_secret_in_the_buffers() {
        after(|c| {
            let _ = c.unlock(false, PHRASE);
        });
        after(|c| {
            let _ = c.unlock(true, &KEY);
        });
    }

    #[test]
    fn activate_leaves_no_secret_in_the_buffers() {
        after(|c| {
            let _ = c.activate(PHRASE);
        });
    }

    #[test]
    fn change_passphrase_leaves_no_secret_in_the_buffers() {
        after(|c| {
            let _ = c.change_passphrase(PHRASE, NEW);
        });
    }

    #[test]
    fn rotate_leaves_no_secret_in_the_buffers() {
        after(|c| {
            let _ = c.rotate(PHRASE, NEW);
        });
    }

    /// La clé de secours rendue est bien la bonne (l'effacement vient
    /// après la copie).
    #[test]
    fn the_recovery_key_is_returned_before_the_wipe() {
        assert_eq!(Client::new(Fake(Answer::Good)).activate(PHRASE), Ok(KEY));
        assert_eq!(
            Client::new(Fake(Answer::Truncated)).rotate(PHRASE, NEW),
            Err(Error::Malformed)
        );
    }

    /// L'effacement ne change pas ce que rend la demande.
    #[test]
    fn secret_requests_still_report_their_outcome() {
        let refused = Err(Error::Refused(Status::BadSecret));
        assert_eq!(
            Client::new(Fake(Answer::Refused)).unlock(false, PHRASE),
            refused
        );
        assert_eq!(
            Client::new(Fake(Answer::Refused)).change_passphrase(PHRASE, NEW),
            Err(Error::Refused(Status::BadSecret))
        );
        assert_eq!(
            Client::new(Fake(Answer::Dead)).unlock(false, PHRASE),
            Err(Error::Link(()))
        );
        assert_eq!(
            Client::new(Fake(Answer::Dead)).change_passphrase(PHRASE, NEW),
            Err(Error::Link(()))
        );
        // Fait, l'ancien secret effacé : la réponse d'avant la 0.22.0.
        assert_eq!(
            Client::new(Fake(Answer::Good)).rotate(PHRASE, NEW),
            Ok((KEY, Old::Erased))
        );
    }

    /// L'appelant peut effacer lui-même, après n'importe quelle demande.
    #[test]
    fn wipe_buffers_clears_both_buffers() {
        let mut client = Client::new(Fake(Answer::Good));
        let _ = client.open(PHRASE, OpenFlags::DIRECTORY);
        assert!(holds(&client.out, PHRASE));
        client.wipe_buffers();
        assert!(client.out.iter().chain(client.inp.iter()).all(|&b| b == 0));
    }

    #[test]
    fn wipe_zeroes_every_byte() {
        let mut buf = [0x5A_u8; 300];
        crate::wipe(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
        crate::wipe(&mut []);
    }
}
