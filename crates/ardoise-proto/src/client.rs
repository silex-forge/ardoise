//! Le client : ce qu'un programme appelle.

use crate::wire::{Expect, Hidden, KeyState, Reply, Request};
use crate::{
    DATA_MAX, Handle, Kind, Metadata, NAME_MAX, OpenFlags, PATH_MAX, RECOVERY_LEN, Status, Words,
};

/// Ce que [`Client::replace`] ajoute au chemin pour nommer le fichier d'à
/// côté où il écrit le nouveau contenu.
pub const REPLACE_SUFFIX: &[u8] = b".~sfs";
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
    /// son nom écrit dans `name` ; `None` après la dernière. Les entrées
    /// viennent dans l'ordre des octets de leur nom : en repassant le nom
    /// reçu, un parcours avance toujours, quoi que réponde le service.
    ///
    /// # Errors
    /// [`Status::BadHandle`], [`Status::NotADirectory`]…
    pub fn next_entry(
        &mut self,
        dir: Handle,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<Entry>, Error<L::Error>> {
        let request = Request::List { handle: dir, after };
        match self.exchange(&request)? {
            Reply::End => Ok(None),
            Reply::Entry { name: found, meta } if found > after => {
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

    /// Métadonnées de l'objet ouvert `handle`.
    ///
    /// # Errors
    /// [`Status::BadHandle`], [`Status::NotFound`] s'il a été supprimé…
    pub fn stat(&mut self, handle: Handle) -> Result<Metadata, Error<L::Error>> {
        match self.exchange(&Request::Stat { handle })? {
            Reply::Meta(meta) => Ok(meta),
            _ => Err(Error::Malformed),
        }
    }

    /// Métadonnées de l'objet nommé `path`.
    ///
    /// # Errors
    /// [`Status::NotFound`]…
    pub fn stat_path(&mut self, path: &[u8]) -> Result<Metadata, Error<L::Error>> {
        match self.exchange(&Request::StatPath { path })? {
            Reply::Meta(meta) => Ok(meta),
            _ => Err(Error::Malformed),
        }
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
        if path.is_empty() || path.len() > REPLACE_PATH_MAX {
            return Err(Error::Unsendable);
        }
        let mut buffer = [0u8; PATH_MAX];
        let len = path.len().saturating_add(REPLACE_SUFFIX.len());
        let temp = buffer.get_mut(..len).ok_or(Error::Unsendable)?;
        let (head, tail) = temp.split_at_mut(path.len());
        head.copy_from_slice(path);
        tail.copy_from_slice(REPLACE_SUFFIX);
        let temp = &*temp;

        let fresh = OpenFlags::WRITE
            .union(OpenFlags::CREATE)
            .union(OpenFlags::EXCLUSIVE);
        let opened = match self.open(temp, fresh) {
            // Reste d'un remplacement mort en route : repris.
            Err(Error::Refused(Status::Exists)) => {
                self.remove(temp)?;
                self.open(temp, fresh)?
            }
            other => other?,
        };
        // Renommé avant d'être fermé : tant qu'il porte son nom d'à côté,
        // le fichier est tenu par une poignée, et le service ne le prend
        // pas pour un reste.
        let installed = self
            .write(opened.handle, 0, data)
            .and_then(|()| self.rename(temp, path, true));
        // Au mieux : si le transport est mort, rien ne part ; et une
        // fermeture refusée ne défait pas un remplacement fait.
        let _ = self.close(opened.handle);
        if installed.is_err() {
            let _ = self.remove(temp);
        }
        installed
    }

    /// Supprime le fichier ou le dossier vide `path`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::NotEmpty`]…
    pub fn remove(&mut self, path: &[u8]) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Remove { path })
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
        self.recovery(&request)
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
        self.perform(&request)
    }

    /// Change la phrase.
    ///
    /// # Errors
    /// [`Status::BadSecret`] (`current` n'ouvre rien), [`Status::Denied`]…
    pub fn change_passphrase(&mut self, current: &[u8], new: &[u8]) -> Result<(), Error<L::Error>> {
        let request = Request::ChangePassphrase {
            current: Hidden(current),
            new: Hidden(new),
        };
        self.perform(&request)
    }

    /// Tourne la clé maîtresse ; rend la clé de secours neuve.
    ///
    /// # Errors
    /// [`Status::BadSecret`], [`Status::Limit`], [`Status::NoSpace`]…
    pub fn rotate(
        &mut self,
        current: &[u8],
        new: &[u8],
    ) -> Result<[u8; RECOVERY_LEN], Error<L::Error>> {
        let request = Request::Rotate {
            current: Hidden(current),
            new: Hidden(new),
        };
        self.recovery(&request)
    }

    /// Reverrouille le volume.
    ///
    /// # Errors
    /// [`Status::NotEmpty`] (des écritures attendent), [`Status::Denied`]…
    pub fn lock(&mut self) -> Result<(), Error<L::Error>> {
        self.perform(&Request::Lock)
    }

    fn recovery(&mut self, request: &Request<'_>) -> Result<[u8; RECOVERY_LEN], Error<L::Error>> {
        let Reply::Data(key) = self.exchange(request)? else {
            return Err(Error::Malformed);
        };
        <[u8; RECOVERY_LEN]>::try_from(key).map_err(|_| Error::Malformed)
    }
}
