//! Les messages, à l'octet.
//!
//! Une demande : le mot 0 est l'opération, les mots 1 à 3 ses arguments,
//! les données un chemin, un nom ou des octets à écrire. Une réponse : le
//! mot 0 est l'état (0 : fait, sinon le code d'un [`Status`]), les mots 1
//! à 3 et les données le résultat. Tout mot inutilisé vaut 0, toute
//! donnée inattendue est un refus : un message n'a qu'une écriture.

use crate::path::{valid_name, valid_path};
use crate::{
    COPY_MAX, DATA_MAX, Handle, Kind, Metadata, OpenFlags, PHRASE_MAX, RECOVERY_LEN, Space, Status,
    Words, time_word, word_time,
};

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
const SPACE: u64 = 22;
const COPY: u64 = 23;
const REMOVE_TREE: u64 = 24;
const VERSION: u64 = 25;

/// Décalage de la taille dans le mot 1 d'une réponse datée : genre dans
/// l'octet bas, taille au-dessus (moins de 2⁵⁶ octets ; le format d'Ardoise
/// borne un fichier à 2⁴⁴).
const SIZE_SHIFT: u32 = 8;
/// Octets de l'espace dans les données de sa réponse : quota, usage, quota
/// d'objets, objets.
const SPACE_LEN: usize = 32;
/// Octets des deux décalages d'une copie.
const OFFSETS_LEN: usize = 16;

/// La demande de mots `words` est-elle une demande de clés (16 à 21),
/// qui porte une phrase ou dont la réponse porte une clé de secours ?
/// Ce que la boucle d'un service efface après l'avoir servie (0.21.1).
#[must_use]
pub const fn is_key_request(words: [u64; 4]) -> bool {
    matches!(words[0], KEY_STATE..=LOCK)
}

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
        /// Avec la date de création (mot 2 = 1, 0.20.0).
        dated: bool,
    },
    /// Métadonnées d'un objet ouvert.
    Stat {
        /// Poignée.
        handle: Handle,
        /// Avec la date de création (mot 2 = 1, 0.20.0).
        dated: bool,
    },
    /// Métadonnées d'un objet nommé.
    StatPath {
        /// Chemin ; vide : le sous-arbre du client.
        path: &'a [u8],
        /// Avec la date de création (mot 2 = 1, 0.20.0).
        dated: bool,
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
    /// L'espace du volume vu par l'appelant (0.20.0).
    Space,
    /// Copie côté service (0.20.0) : jusqu'à [`COPY_MAX`] octets de `from`
    /// à `to`, sans passer par le client. Rend les octets copiés ; moins
    /// que demandé : la source était finie.
    Copy {
        /// Poignée d'un fichier, à lire.
        from: Handle,
        /// Premier octet lu.
        from_offset: u64,
        /// Poignée d'un fichier ouvert en écriture.
        to: Handle,
        /// Premier octet écrit.
        to_offset: u64,
        /// Octets, 1 à [`COPY_MAX`].
        len: u32,
    },
    /// Supprime `path` et tout ce qu'il contient (0.21.0) : le dossier
    /// disparaît d'un coup, puis le service le vide.
    RemoveTree {
        /// Chemin, relatif à la racine de l'appelant.
        path: &'a [u8],
    },
    /// Numéro de version du dossier ouvert `handle` (0.21.0) : il change à
    /// chaque modification d'une de ses entrées (créée, retirée, renommée,
    /// écrite) ; égal, rien n'a changé depuis.
    Version {
        /// Poignée d'un dossier.
        handle: Handle,
    },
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
    /// [`Reply::DatedEntry`] ou [`Reply::End`] (0.20.0).
    DatedEntry,
    /// [`Reply::DatedMeta`] (0.20.0).
    DatedMeta,
    /// [`Reply::Space`] (0.20.0).
    Space,
    /// [`Reply::Copied`] (0.20.0).
    Copied,
    /// [`Reply::Synced`].
    Synced,
    /// [`Reply::Version`] (0.21.0).
    Version,
    /// [`Reply::Derived`].
    Derived,
    /// [`Reply::Rekeyed`] (0.22.0).
    Rekeyed,
    /// [`Reply::NewKey`] (0.22.0).
    NewKey,
}

/// Ce qu'une opération de clés **faite** (changement de phrase, rotation)
/// laisse de l'ancien secret sur le périphérique (0.22.0). Effacé ou non,
/// l'opération tient : c'est le nouveau secret qui ouvre au démarrage
/// suivant. [`Old::Unsettled`] seul ne le promet pas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Old {
    /// Effacé : l'ancienne table des clés et ce que l'opération a libéré
    /// sont à zéro, vidage confirmé.
    Erased,
    /// Non confirmé effacé : le périphérique a refusé pendant
    /// l'effacement. Le service le dit à son journal et le reprend à son
    /// démarrage suivant ; d'ici là, qui lit le disque et connaît l'ancien
    /// secret peut encore ouvrir le volume.
    Left,
    /// Rotation d'issue incertaine : l'ancien secret ou le nouveau ouvrira
    /// au démarrage suivant. Garder les deux phrases **et** les deux clés
    /// de secours, dont celle rendue ici. Un changement de phrase répond
    /// [`Status::Unsettled`].
    Unsettled,
}

impl Old {
    /// Valeur sur le fil.
    #[must_use]
    pub const fn code(self) -> u64 {
        match self {
            Self::Erased => 0,
            Self::Left => 1,
            Self::Unsettled => 2,
        }
    }

    /// L'inverse de [`Old::code`].
    #[must_use]
    pub const fn from_code(code: u64) -> Option<Self> {
        match code {
            0 => Some(Self::Erased),
            1 => Some(Self::Left),
            2 => Some(Self::Unsettled),
            _ => None,
        }
    }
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

/// Le mot 2 d'une demande qui peut être datée : 0 ou 1.
fn dated(word: u64) -> Result<bool, Status> {
    match word {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Status::BadRequest),
    }
}

/// Un mot de 64 bits, petit-boutiste, en tête de `data`.
fn le_word(data: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(..8)?.try_into().ok()?))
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
            Self::Read { .. } | Self::ReadLink { .. } | Self::KeyState | Self::Activate { .. } => {
                Expect::Data
            }
            Self::Rotate { .. } => Expect::NewKey,
            Self::ChangePassphrase { .. } => Expect::Rekeyed,
            Self::Write { .. } => Expect::Written,
            Self::List { dated: false, .. } => Expect::Entry,
            Self::List { dated: true, .. } => Expect::DatedEntry,
            Self::Stat { dated: false, .. } | Self::StatPath { dated: false, .. } => Expect::Meta,
            Self::Stat { dated: true, .. } | Self::StatPath { dated: true, .. } => {
                Expect::DatedMeta
            }
            Self::Space => Expect::Space,
            Self::Copy { .. } => Expect::Copied,
            Self::Sync => Expect::Synced,
            Self::Version { .. } => Expect::Version,
            Self::Derive { .. } | Self::Private { .. } => Expect::Derived,
            Self::Release
            | Self::Unlock { .. }
            | Self::Lock
            | Self::Close { .. }
            | Self::Truncate { .. }
            | Self::MakeDir { .. }
            | Self::Rename { .. }
            | Self::Remove { .. }
            | Self::RemoveTree { .. } => Expect::Done,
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
            Self::List {
                handle,
                after,
                dated,
            } => (
                [LIST, raw(handle), u64::from(*dated), 0],
                fill(out, &[after])?,
            ),
            Self::Stat { handle, dated } => ([STAT, raw(handle), u64::from(*dated), 0], 0),
            Self::StatPath { path, dated } => {
                ([STAT, 0, u64::from(*dated), 0], fill(out, &[path])?)
            }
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
            Self::RemoveTree { path } => ([REMOVE_TREE, 0, 0, 0], fill(out, &[path])?),
            Self::Version { handle } => ([VERSION, raw(handle), 0, 0], 0),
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
            Self::Space => ([SPACE, 0, 0, 0], 0),
            Self::Copy {
                from,
                from_offset,
                to,
                to_offset,
                len,
            } => (
                [COPY, raw(from), raw(to), u64::from(*len)],
                fill(out, &[&from_offset.to_le_bytes(), &to_offset.to_le_bytes()])?,
            ),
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
                zero(&[c])?;
                let dated = dated(b)?;
                let handle = handle(a)?;
                if !data.is_empty() && !valid_name(data) {
                    return Err(Status::InvalidName);
                }
                Ok(Self::List {
                    handle,
                    after: data,
                    dated,
                })
            }
            STAT => {
                zero(&[c])?;
                let dated = dated(b)?;
                if a == 0 {
                    return Ok(Self::StatPath {
                        path: path(data)?,
                        dated,
                    });
                }
                empty(data)?;
                Ok(Self::Stat {
                    handle: handle(a)?,
                    dated,
                })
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
            SPACE => {
                zero(&[a, b, c])?;
                empty(data)?;
                Ok(Self::Space)
            }
            COPY => {
                let len = u32::try_from(c)
                    .ok()
                    .filter(|&len| len != 0 && len <= COPY_MAX)
                    .ok_or(Status::BadRequest)?;
                if data.len() != OFFSETS_LEN {
                    return Err(Status::BadRequest);
                }
                let (from, to) = (handle(a)?, handle(b)?);
                let from_offset = le_word(data).ok_or(Status::BadRequest)?;
                let to_offset = data.get(8..).and_then(le_word).ok_or(Status::BadRequest)?;
                let n = usize::try_from(len).map_err(|_| Status::BadRequest)?;
                span(from_offset, n)?;
                span(to_offset, n)?;
                Ok(Self::Copy {
                    from,
                    from_offset,
                    to,
                    to_offset,
                    len,
                })
            }
            REMOVE_TREE => {
                zero(&[a, b, c])?;
                Ok(Self::RemoveTree { path: named(data)? })
            }
            VERSION => {
                zero(&[b, c])?;
                empty(data)?;
                Ok(Self::Version { handle: handle(a)? })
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
    /// Octets secrets (la clé de secours), rendus par le service (0.21.1) :
    /// sur le fil comme [`Reply::Data`], qu'un client reçoit ; seul leur
    /// `Debug` diffère (`Hidden(…)`).
    Secret(Hidden<'a>),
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
    /// Métadonnées, sans la création.
    Meta(Metadata),
    /// Une entrée de dossier, datée (0.20.0).
    DatedEntry {
        /// Nom.
        name: &'a [u8],
        /// Métadonnées, création comprise.
        meta: Metadata,
    },
    /// Métadonnées, création comprise (0.20.0).
    DatedMeta(Metadata),
    /// L'espace du volume vu par le client (0.20.0).
    Space(Space),
    /// Octets copiés par le service, au plus [`COPY_MAX`] (0.20.0).
    Copied(u32),
    /// Tout est validé.
    Synced {
        /// Génération du volume.
        generation: u64,
    },
    /// Poignée dérivée : le message en porte une, du noyau.
    Derived,
    /// Numéro de version d'un dossier (0.21.0).
    Version(u64),
    /// Phrase changée (0.22.0) ; sur le fil comme [`Reply::Done`] quand
    /// l'ancien secret est effacé, le mot 2 à 1 sinon.
    Rekeyed(Old),
    /// Clé maîtresse tournée (0.22.0) : la clé de secours neuve et ce
    /// qu'il reste de l'ancien secret ; sur le fil comme [`Reply::Data`]
    /// quand il est effacé, le mot 2 au code d'[`Old`] sinon.
    NewKey {
        /// La clé de secours neuve.
        key: Hidden<'a>,
        /// Ce qu'il reste de l'ancien secret.
        old: Old,
    },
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
            Self::Data(data) | Self::Secret(Hidden(data)) => (
                Expect::Data,
                [0, u64::try_from(data.len()).ok()?, 0, 0],
                fill(out, &[data])?,
            ),
            Self::Written(count) => (Expect::Written, [0, u64::from(*count), 0, 0], 0),
            Self::Entry { name, meta } => (Expect::Entry, meta_words(meta), fill(out, &[name])?),
            Self::End => (Expect::Entry, [0; 4], 0),
            Self::Meta(meta) => (Expect::Meta, meta_words(meta), 0),
            Self::DatedEntry { name, meta } => {
                (Expect::DatedEntry, dated_words(meta)?, fill(out, &[name])?)
            }
            Self::DatedMeta(meta) => (Expect::DatedMeta, dated_words(meta)?, 0),
            Self::Space(space) => (
                Expect::Space,
                [0, space.total, space.free, 0],
                fill(
                    out,
                    &[
                        &space.limit.to_le_bytes(),
                        &space.used.to_le_bytes(),
                        &space.objects_limit.to_le_bytes(),
                        &space.objects.to_le_bytes(),
                    ],
                )?,
            ),
            Self::Copied(count) => (Expect::Copied, [0, u64::from(*count), 0, 0], 0),
            Self::Synced { generation } => (Expect::Synced, [0, *generation, 0, 0], 0),
            Self::Derived => (Expect::Derived, [0, 1, 0, 0], 0),
            Self::Version(v) => (Expect::Version, [0, *v, 0, 0], 0),
            Self::Rekeyed(old) => (Expect::Rekeyed, [0, 0, old.code(), 0], 0),
            Self::NewKey {
                key: Hidden(key),
                old,
            } => (
                Expect::NewKey,
                [0, u64::try_from(key.len()).ok()?, old.code(), 0],
                fill(out, &[key])?,
            ),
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
            Expect::Entry | Expect::DatedEntry => {
                if a == 0 {
                    return (b == 0 && c == 0 && bare).then_some(Self::End);
                }
                if expect == Expect::Entry {
                    let kind = Kind::from_code(a)?;
                    return valid_name(data).then_some(Self::Entry {
                        name: data,
                        meta: meta(kind, b, c, None),
                    });
                }
                let meta = dated_meta(a, b, c)?;
                valid_name(data).then_some(Self::DatedEntry { name: data, meta })
            }
            Expect::Meta => {
                let kind = Kind::from_code(a)?;
                bare.then_some(Self::Meta(meta(kind, b, c, None)))
            }
            Expect::DatedMeta => bare.then_some(Self::DatedMeta(dated_meta(a, b, c)?)),
            Expect::Space => {
                if c != 0 || data.len() != SPACE_LEN {
                    return None;
                }
                let at = |from: usize| data.get(from..).and_then(le_word);
                Some(Self::Space(Space {
                    total: a,
                    free: b,
                    limit: at(0)?,
                    used: at(8)?,
                    objects_limit: at(16)?,
                    objects: at(24)?,
                }))
            }
            Expect::Copied => {
                let count = u32::try_from(a).ok().filter(|&n| n <= COPY_MAX)?;
                (b == 0 && c == 0 && bare).then_some(Self::Copied(count))
            }
            Expect::Synced => (b == 0 && c == 0 && bare).then_some(Self::Synced { generation: a }),
            Expect::Derived => (a == 1 && b == 0 && c == 0 && bare).then_some(Self::Derived),
            Expect::Version => (b == 0 && c == 0 && bare).then_some(Self::Version(a)),
            Expect::Rekeyed => {
                // Un changement de phrase incertain est un refus, pas ceci.
                let old = Old::from_code(b).filter(|old| *old != Old::Unsettled)?;
                (a == 0 && c == 0 && bare).then_some(Self::Rekeyed(old))
            }
            Expect::NewKey => {
                let old = Old::from_code(b)?;
                (c == 0 && u64::try_from(data.len()).ok() == Some(a)).then_some(Self::NewKey {
                    key: Hidden(data),
                    old,
                })
            }
        }
    }
}

/// Mots 1 à 3 de métadonnées : genre, taille, modification (0 : inconnue).
const fn meta_words(meta: &Metadata) -> Words {
    [0, meta.kind.code(), meta.size, time_word(meta.modified)]
}

/// Métadonnées d'une réponse.
const fn meta(kind: Kind, size: u64, modified: u64, created: Option<u64>) -> Metadata {
    Metadata {
        kind,
        size,
        created,
        modified: word_time(modified),
    }
}

/// Mots 1 à 3 d'une réponse datée : genre et taille, création,
/// modification ; `None` pour une taille de 2⁵⁶ octets ou plus.
fn dated_words(meta: &Metadata) -> Option<Words> {
    (meta.size >> (64 - SIZE_SHIFT) == 0).then_some([
        0,
        meta.kind.code() | (meta.size << SIZE_SHIFT),
        time_word(meta.created),
        time_word(meta.modified),
    ])
}

/// Métadonnées d'une réponse datée.
fn dated_meta(packed: u64, created: u64, modified: u64) -> Option<Metadata> {
    Some(Metadata {
        kind: Kind::from_code(packed & 0xFF)?,
        size: packed >> SIZE_SHIFT,
        created: word_time(created),
        modified: word_time(modified),
    })
}
