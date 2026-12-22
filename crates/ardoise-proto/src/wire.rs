//! Les messages, à l'octet.
//!
//! Une demande : le mot 0 est l'opération, les mots 1 à 3 ses arguments,
//! les données un chemin, un nom ou des octets à écrire. Une réponse : le
//! mot 0 est l'état (0 : fait, sinon le code d'un [`Status`]), les mots 1
//! à 3 et les données le résultat. Tout mot inutilisé vaut 0, toute
//! donnée inattendue est un refus : un message n'a qu'une écriture.

use crate::path::{valid_name, valid_path};
use crate::{DATA_MAX, Handle, Kind, Metadata, OpenFlags, PHRASE_MAX, RECOVERY_LEN, Status, Words};

const OPEN: u64 = 1;
const CLOSE: u64 = 2;
const READ: u64 = 3;
const WRITE: u64 = 4;
const TRUNCATE: u64 = 5;
const LIST: u64 = 6;
const STAT: u64 = 7;
const MAKE_DIR: u64 = 8;
const RENAME: u64 = 9;
const REMOVE: u64 = 10;
const SYNC: u64 = 11;
const READ_LINK: u64 = 12;
const DERIVE: u64 = 13;
const RELEASE: u64 = 14;
const PRIVATE: u64 = 15;
const KEY_STATE: u64 = 16;
const ACTIVATE: u64 = 17;
const UNLOCK: u64 = 18;
const CHANGE_PASSPHRASE: u64 = 19;
const ROTATE: u64 = 20;
const LOCK: u64 = 21;

/// Octets secrets d'une demande (phrase, clé de secours) : ils ne
/// s'affichent jamais, même au débogage (`{:?}` rend `Hidden(…)`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Hidden<'a>(pub &'a [u8]);

impl core::fmt::Debug for Hidden<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Hidden(…)")
    }
}

/// État du chiffrement du volume, tel que [`Request::KeyState`] le rend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyState {
    /// Volume en clair : rien à déverrouiller, [`Request::Activate`]
    /// possible.
    Clear,
    /// Chiffré, verrouillé.
    Locked,
    /// Chiffré, déverrouillé.
    Unlocked,
}

impl KeyState {
    /// Octet dans une réponse.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Clear => 0,
            Self::Locked => 1,
            Self::Unlocked => 2,
        }
    }

    /// État d'un octet ; `None` s'il est inconnu.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Clear),
            1 => Some(Self::Locked),
            2 => Some(Self::Unlocked),
            _ => None,
        }
    }
}

/// Une demande d'un client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request<'a> {
    /// Ouvre un fichier ou un dossier ; rend une poignée.
    Open {
        /// Chemin ; vide : le sous-arbre du client (un dossier).
        path: &'a [u8],
        /// Drapeaux, cohérents.
        flags: OpenFlags,
    },
    /// Ferme une poignée.
    Close {
        /// Poignée.
        handle: Handle,
    },
    /// Lit un fichier ouvert.
    Read {
        /// Poignée d'un fichier.
        handle: Handle,
        /// Premier octet lu.
        offset: u64,
        /// Octets demandés, 1 à 256. Moins d'octets rendus : fin du
        /// fichier.
        len: u16,
    },
    /// Écrit dans un fichier ouvert en écriture, agrandi au besoin.
    Write {
        /// Poignée d'un fichier.
        handle: Handle,
        /// Premier octet écrit.
        offset: u64,
        /// Octets, 1 à 256 ; tous écrits, ou aucun.
        data: &'a [u8],
    },
    /// Fixe la taille d'un fichier ouvert en écriture.
    Truncate {
        /// Poignée d'un fichier.
        handle: Handle,
        /// Taille en octets.
        size: u64,
    },
    /// Rend l'entrée d'un dossier qui suit `after` dans l'ordre des octets.
    List {
        /// Poignée d'un dossier.
        handle: Handle,
        /// Nom de l'entrée précédente ; vide : la première.
        after: &'a [u8],
    },
    /// Métadonnées d'un objet ouvert.
    Stat {
        /// Poignée.
        handle: Handle,
    },
    /// Métadonnées d'un objet nommé.
    StatPath {
        /// Chemin ; vide : le sous-arbre du client.
        path: &'a [u8],
    },
    /// Crée un dossier (création exclusive).
    MakeDir {
        /// Chemin, non vide.
        path: &'a [u8],
    },
    /// Renomme ou déplace une entrée dans le sous-arbre.
    Rename {
        /// Chemin de départ, non vide.
        from: &'a [u8],
        /// Chemin d'arrivée, non vide ; les deux tiennent en 256 octets.
        to: &'a [u8],
        /// Remplacer une cible existante de même genre.
        replace: bool,
    },
    /// Supprime un fichier ou un dossier vide.
    Remove {
        /// Chemin, non vide.
        path: &'a [u8],
    },
    /// Valide tout ce qui précède : au retour, c'est durable.
    Sync,
    /// Rend la cible d'un lien symbolique, sans la suivre.
    ReadLink {
        /// Chemin du lien, non vide.
        path: &'a [u8],
    },
    /// Une poignée d'accès neuve, bornée au dossier `path` du sous-arbre
    /// de l'appelant : en écriture seulement si l'appelant écrit. La
    /// réponse la porte (une poignée du noyau, transmissible).
    Derive {
        /// Dossier, depuis le sous-arbre de l'appelant (vide : lui-même).
        path: &'a [u8],
        /// Écriture demandée : refusée à qui ne l'a pas.
        write: bool,
    },
    /// L'appelant, qui tient une poignée dérivée, y renonce : elle et
    /// celles qui en sont dérivées cessent partout de servir.
    Release,
    /// Une poignée d'accès neuve, bornée au dossier privé de l'appelant
    /// (0.17.0) : celui que le service lui associe, que lui seul atteint.
    /// Rien ne le nomme : le service le déduit de l'appelant. La réponse
    /// porte la poignée, comme pour [`Request::Derive`].
    Private {
        /// Écriture demandée.
        write: bool,
    },
    /// L'état du chiffrement du volume (0.19.0) : une donnée d'un octet
    /// ([`KeyState::code`]).
    KeyState,
    /// Reformate le volume en volume **neuf et chiffré** sous `phrase`, et
    /// rend la clé de secours (32 octets), une seule fois. Tout ce que
    /// tenait le volume est perdu.
    Activate {
        /// Phrase, 1 à [`PHRASE_MAX`] octets.
        phrase: Hidden<'a>,
    },
    /// Déverrouille le volume.
    Unlock {
        /// `secret` est la clé de secours (32 octets), sinon la phrase.
        recovery: bool,
        /// Phrase ou clé de secours.
        secret: Hidden<'a>,
    },
    /// Change la phrase ; la clé de secours ne change pas.
    ChangePassphrase {
        /// Phrase actuelle.
        current: Hidden<'a>,
        /// Phrase nouvelle, 1 à [`PHRASE_MAX`] octets.
        new: Hidden<'a>,
    },
    /// Tourne la clé maîtresse : tout le chiffré est rescellé, la phrase
    /// devient `new`, et une clé de secours neuve est rendue (32 octets).
    Rotate {
        /// Phrase actuelle.
        current: Hidden<'a>,
        /// Phrase nouvelle.
        new: Hidden<'a>,
    },
    /// Reverrouille le volume : les clés sont effacées.
    Lock,
}

/// Forme de la réponse qu'une demande attend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    /// [`Reply::Done`].
    Done,
    /// [`Reply::Opened`].
    Opened,
    /// [`Reply::Data`].
    Data,
    /// [`Reply::Written`].
    Written,
    /// [`Reply::Entry`] ou [`Reply::End`].
    Entry,
    /// [`Reply::Meta`].
    Meta,
    /// [`Reply::Synced`].
    Synced,
    /// [`Reply::Derived`].
    Derived,
}

/// Copie `parts` bout à bout dans `out` ; `None` si cela dépasse.
fn fill(out: &mut [u8; DATA_MAX], parts: &[&[u8]]) -> Option<usize> {
    let mut at = 0usize;
    for part in parts {
        let end = at.checked_add(part.len())?;
        out.get_mut(at..end)?.copy_from_slice(part);
        at = end;
    }
    Some(at)
}

fn zero(words: &[u64]) -> Result<(), Status> {
    if words.iter().all(|&word| word == 0) {
        Ok(())
    } else {
        Err(Status::BadRequest)
    }
}

fn empty(data: &[u8]) -> Result<(), Status> {
    if data.is_empty() {
        Ok(())
    } else {
        Err(Status::BadRequest)
    }
}

fn handle(word: u64) -> Result<Handle, Status> {
    Handle::from_word(word).ok_or(Status::BadHandle)
}

fn path(data: &[u8]) -> Result<&[u8], Status> {
    if valid_path(data) {
        Ok(data)
    } else {
        Err(Status::InvalidName)
    }
}

/// Un chemin qui nomme une entrée : valide et non vide.
fn named(data: &[u8]) -> Result<&[u8], Status> {
    if data.is_empty() {
        Err(Status::InvalidName)
    } else {
        path(data)
    }
}

/// Une phrase : 1 à [`PHRASE_MAX`] octets, quels qu'ils soient.
fn phrase(data: &[u8]) -> Result<Hidden<'_>, Status> {
    if data.is_empty() || data.len() > PHRASE_MAX {
        Err(Status::BadRequest)
    } else {
        Ok(Hidden(data))
    }
}

/// `offset + len` tient-il dans 64 bits ?
fn span(offset: u64, len: usize) -> Result<(), Status> {
    u64::try_from(len)
        .ok()
        .and_then(|len| offset.checked_add(len))
        .map(|_| ())
        .ok_or(Status::TooLarge)
}

impl<'a> Request<'a> {
    /// Forme de la réponse attendue.
    #[must_use]
    pub const fn expect(&self) -> Expect {
        match self {
            Self::Open { .. } => Expect::Opened,
            Self::Read { .. }
            | Self::ReadLink { .. }
            | Self::KeyState
            | Self::Activate { .. }
            | Self::Rotate { .. } => Expect::Data,
            Self::Write { .. } => Expect::Written,
            Self::List { .. } => Expect::Entry,
            Self::Stat { .. } | Self::StatPath { .. } => Expect::Meta,
            Self::Sync => Expect::Synced,
            Self::Derive { .. } | Self::Private { .. } => Expect::Derived,
            Self::Release
            | Self::Unlock { .. }
            | Self::ChangePassphrase { .. }
            | Self::Lock
            | Self::Close { .. }
            | Self::Truncate { .. }
            | Self::MakeDir { .. }
            | Self::Rename { .. }
            | Self::Remove { .. } => Expect::Done,
        }
    }

    /// Les mots de la demande, ses données dans `out` et leur longueur ;
    /// `None` pour une demande que le service refuserait à la lecture
    /// (chemin invalide, longueur hors bornes, drapeaux incohérents) : elle
    /// ne part pas.
    #[must_use]
    pub fn encode(&self, out: &mut [u8; DATA_MAX]) -> Option<(Words, usize)> {
        let (words, len) = self.put(out)?;
        Request::decode(words, out.get(..len)?).ok()?;
        Some((words, len))
    }

    fn put(&self, out: &mut [u8; DATA_MAX]) -> Option<(Words, usize)> {
        let raw = |handle: &Handle| u64::from(handle.raw());
        Some(match self {
            Self::Open { path, flags } => {
                ([OPEN, u64::from(flags.bits()), 0, 0], fill(out, &[path])?)
            }
            Self::Close { handle } => ([CLOSE, raw(handle), 0, 0], 0),
            Self::Read {
                handle,
                offset,
                len,
            } => ([READ, raw(handle), *offset, u64::from(*len)], 0),
            Self::Write {
                handle,
                offset,
                data,
            } => ([WRITE, raw(handle), *offset, 0], fill(out, &[data])?),
            Self::Truncate { handle, size } => ([TRUNCATE, raw(handle), *size, 0], 0),
            Self::List { handle, after } => ([LIST, raw(handle), 0, 0], fill(out, &[after])?),
            Self::Stat { handle } => ([STAT, raw(handle), 0, 0], 0),
            Self::StatPath { path } => ([STAT, 0, 0, 0], fill(out, &[path])?),
            Self::MakeDir { path } => ([MAKE_DIR, 0, 0, 0], fill(out, &[path])?),
            Self::Rename { from, to, replace } => (
                [
                    RENAME,
                    u64::try_from(from.len()).ok()?,
                    u64::from(*replace),
                    0,
                ],
                fill(out, &[from, to])?,
            ),
            Self::Remove { path } => ([REMOVE, 0, 0, 0], fill(out, &[path])?),
            Self::Sync => ([SYNC, 0, 0, 0], 0),
            Self::ReadLink { path } => ([READ_LINK, 0, 0, 0], fill(out, &[path])?),
            Self::Derive { path, write } => {
                ([DERIVE, u64::from(*write), 0, 0], fill(out, &[path])?)
            }
            Self::Release => ([RELEASE, 0, 0, 0], 0),
            Self::Private { write } => ([PRIVATE, u64::from(*write), 0, 0], 0),
            Self::KeyState => ([KEY_STATE, 0, 0, 0], 0),
            Self::Activate { phrase } => ([ACTIVATE, 0, 0, 0], fill(out, &[phrase.0])?),
            Self::Unlock { recovery, secret } => (
                [UNLOCK, u64::from(*recovery), 0, 0],
                fill(out, &[secret.0])?,
            ),
            Self::ChangePassphrase { current, new } => (
                [
                    CHANGE_PASSPHRASE,
                    u64::try_from(current.0.len()).ok()?,
                    0,
                    0,
                ],
                fill(out, &[current.0, new.0])?,
            ),
            Self::Rotate { current, new } => (
                [ROTATE, u64::try_from(current.0.len()).ok()?, 0, 0],
                fill(out, &[current.0, new.0])?,
            ),
            Self::Lock => ([LOCK, 0, 0, 0], 0),
        })
    }

    /// La demande que portent `words` et `data`.
    ///
    /// # Errors
    /// Le refus à rendre : [`Status::BadRequest`], [`Status::BadHandle`],
    /// [`Status::InvalidName`] ou [`Status::TooLarge`].
    pub fn decode(words: Words, data: &'a [u8]) -> Result<Self, Status> {
        let [op, a, b, c] = words;
        if data.len() > DATA_MAX {
            return Err(Status::BadRequest);
        }
        match op {
            OPEN => {
                zero(&[b, c])?;
                let flags = OpenFlags::from_word(a).ok_or(Status::BadRequest)?;
                Ok(Self::Open {
                    path: path(data)?,
                    flags,
                })
            }
            CLOSE => {
                zero(&[b, c])?;
                empty(data)?;
                Ok(Self::Close { handle: handle(a)? })
            }
            READ => {
                empty(data)?;
                let len = u16::try_from(c)
                    .ok()
                    .filter(|&len| len != 0 && usize::from(len) <= DATA_MAX)
                    .ok_or(Status::BadRequest)?;
                let handle = handle(a)?;
                span(b, usize::from(len))?;
                Ok(Self::Read {
                    handle,
                    offset: b,
                    len,
                })
            }
            WRITE => {
                zero(&[c])?;
                if data.is_empty() {
                    return Err(Status::BadRequest);
                }
                let handle = handle(a)?;
                span(b, data.len())?;
                Ok(Self::Write {
                    handle,
                    offset: b,
                    data,
                })
            }
            TRUNCATE => {
                zero(&[c])?;
                empty(data)?;
                Ok(Self::Truncate {
                    handle: handle(a)?,
                    size: b,
                })
            }
            LIST => {
                zero(&[b, c])?;
                let handle = handle(a)?;
                if !data.is_empty() && !valid_name(data) {
                    return Err(Status::InvalidName);
                }
                Ok(Self::List {
                    handle,
                    after: data,
                })
            }
            STAT => {
                zero(&[b, c])?;
                if a == 0 {
                    return Ok(Self::StatPath { path: path(data)? });
                }
                empty(data)?;
                Ok(Self::Stat { handle: handle(a)? })
            }
            MAKE_DIR => {
                zero(&[a, b, c])?;
                Ok(Self::MakeDir { path: named(data)? })
            }
            RENAME => {
                zero(&[c])?;
                let replace = match b {
                    0 => false,
                    1 => true,
                    _ => return Err(Status::BadRequest),
                };
                let (from, to) = usize::try_from(a)
                    .ok()
                    .and_then(|cut| data.split_at_checked(cut))
                    .ok_or(Status::BadRequest)?;
                Ok(Self::Rename {
                    from: named(from)?,
                    to: named(to)?,
                    replace,
                })
            }
            REMOVE => {
                zero(&[a, b, c])?;
                Ok(Self::Remove { path: named(data)? })
            }
            SYNC => {
                zero(&[a, b, c])?;
                empty(data)?;
                Ok(Self::Sync)
            }
            READ_LINK => {
                zero(&[a, b, c])?;
                Ok(Self::ReadLink { path: named(data)? })
            }
            DERIVE => {
                zero(&[b, c])?;
                let write = match a {
                    0 => false,
                    1 => true,
                    _ => return Err(Status::BadRequest),
                };
                Ok(Self::Derive {
                    path: path(data)?,
                    write,
                })
            }
            RELEASE => {
                zero(&[a, b, c])?;
                empty(data)?;
                Ok(Self::Release)
            }
            PRIVATE => {
                zero(&[b, c])?;
                empty(data)?;
                let write = match a {
                    0 => false,
                    1 => true,
                    _ => return Err(Status::BadRequest),
                };
                Ok(Self::Private { write })
            }
            KEY_STATE | LOCK => {
                zero(&[a, b, c])?;
                empty(data)?;
                Ok(if op == LOCK {
                    Self::Lock
                } else {
                    Self::KeyState
                })
            }
            ACTIVATE => {
                zero(&[a, b, c])?;
                Ok(Self::Activate {
                    phrase: phrase(data)?,
                })
            }
            UNLOCK => {
                zero(&[b, c])?;
                let recovery = match a {
                    0 => false,
                    1 => true,
                    _ => return Err(Status::BadRequest),
                };
                let secret = if recovery {
                    if data.len() != RECOVERY_LEN {
                        return Err(Status::BadRequest);
                    }
                    Hidden(data)
                } else {
                    phrase(data)?
                };
                Ok(Self::Unlock { recovery, secret })
            }
            CHANGE_PASSPHRASE | ROTATE => {
                zero(&[b, c])?;
                let at = usize::try_from(a).map_err(|_| Status::BadRequest)?;
                let (current, new) = data.split_at_checked(at).ok_or(Status::BadRequest)?;
                let (current, new) = (phrase(current)?, phrase(new)?);
                Ok(if op == ROTATE {
                    Self::Rotate { current, new }
                } else {
                    Self::ChangePassphrase { current, new }
                })
            }
            _ => Err(Status::BadRequest),
        }
    }
}

/// Une réponse du service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply<'a> {
    /// Refus : la demande est sans effet.
    Refused(Status),
    /// Fait, sans résultat.
    Done,
    /// Objet ouvert.
    Opened {
        /// Poignée, à fermer.
        handle: Handle,
        /// Genre de l'objet.
        kind: Kind,
        /// Octets (fichier) ou entrées (dossier).
        size: u64,
    },
    /// Octets lus ; moins que demandé : fin du fichier.
    Data(&'a [u8]),
    /// Octets écrits, 1 à 256.
    Written(u16),
    /// Une entrée de dossier.
    Entry {
        /// Nom.
        name: &'a [u8],
        /// Métadonnées.
        meta: Metadata,
    },
    /// Plus d'entrée.
    End,
    /// Métadonnées.
    Meta(Metadata),
    /// Tout est validé.
    Synced {
        /// Génération du volume.
        generation: u64,
    },
    /// Poignée dérivée : le message en porte une, du noyau.
    Derived,
}

impl<'a> Reply<'a> {
    /// Les mots de la réponse, ses données dans `out` et leur longueur ;
    /// `None` pour une réponse qu'un client refuserait (données de plus de
    /// 256 octets, nom invalide, écriture de 0 octet).
    #[must_use]
    pub fn encode(&self, out: &mut [u8; DATA_MAX]) -> Option<(Words, usize)> {
        let (expect, words, len) = self.put(out)?;
        Reply::decode(expect, words, out.get(..len)?)?;
        Some((words, len))
    }

    fn put(&self, out: &mut [u8; DATA_MAX]) -> Option<(Expect, Words, usize)> {
        Some(match self {
            Self::Refused(status) => (Expect::Done, [status.code(), 0, 0, 0], 0),
            Self::Done => (Expect::Done, [0; 4], 0),
            Self::Opened { handle, kind, size } => (
                Expect::Opened,
                [0, u64::from(handle.raw()), kind.code(), *size],
                0,
            ),
            Self::Data(data) => (
                Expect::Data,
                [0, u64::try_from(data.len()).ok()?, 0, 0],
                fill(out, &[data])?,
            ),
            Self::Written(count) => (Expect::Written, [0, u64::from(*count), 0, 0], 0),
            Self::Entry { name, meta } => (
                Expect::Entry,
                [0, meta.kind.code(), meta.size, meta.modified],
                fill(out, &[name])?,
            ),
            Self::End => (Expect::Entry, [0; 4], 0),
            Self::Meta(meta) => (
                Expect::Meta,
                [0, meta.kind.code(), meta.size, meta.modified],
                0,
            ),
            Self::Synced { generation } => (Expect::Synced, [0, *generation, 0, 0], 0),
            Self::Derived => (Expect::Derived, [0, 1, 0, 0], 0),
        })
    }

    /// La réponse que portent `words` et `data`, de la forme `expect` ou
    /// un refus ; `None` si elle n'est ni l'une ni l'autre.
    #[must_use]
    pub fn decode(expect: Expect, words: Words, data: &'a [u8]) -> Option<Self> {
        let [status, a, b, c] = words;
        if data.len() > DATA_MAX {
            return None;
        }
        let bare = data.is_empty();
        if status != 0 {
            let status = Status::from_code(status)?;
            return (a == 0 && b == 0 && c == 0 && bare).then_some(Self::Refused(status));
        }
        match expect {
            Expect::Done => (a == 0 && b == 0 && c == 0 && bare).then_some(Self::Done),
            Expect::Opened => {
                let handle = Handle::from_word(a)?;
                let kind = Kind::from_code(b)?;
                bare.then_some(Self::Opened {
                    handle,
                    kind,
                    size: c,
                })
            }
            Expect::Data => (b == 0 && c == 0 && u64::try_from(data.len()).ok() == Some(a))
                .then_some(Self::Data(data)),
            Expect::Written => {
                let count = u16::try_from(a)
                    .ok()
                    .filter(|&count| count != 0 && usize::from(count) <= DATA_MAX)?;
                (b == 0 && c == 0 && bare).then_some(Self::Written(count))
            }
            Expect::Entry => {
                if a == 0 {
                    return (b == 0 && c == 0 && bare).then_some(Self::End);
                }
                let kind = Kind::from_code(a)?;
                valid_name(data).then_some(Self::Entry {
                    name: data,
                    meta: Metadata {
                        kind,
                        size: b,
                        modified: c,
                    },
                })
            }
            Expect::Meta => {
                let kind = Kind::from_code(a)?;
                bare.then_some(Self::Meta(Metadata {
                    kind,
                    size: b,
                    modified: c,
                }))
            }
            Expect::Synced => (b == 0 && c == 0 && bare).then_some(Self::Synced { generation: a }),
            Expect::Derived => (a == 1 && b == 0 && c == 0 && bare).then_some(Self::Derived),
        }
    }
}
