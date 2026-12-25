//! Protocole de fichiers d'Ardoise (`SFS1`) entre le service et ses
//! clients.
//!
//! Le service de fichiers est un processus isolé ; ses clients aussi. Ils
//! se parlent par les messages de Basalte : le client appelle, le service
//! répond aussitôt, quatre mots et au plus 256 octets dans chaque sens.
//! Cette crate tient les deux côtés du protocole, sans aucun appel au
//! noyau :
//!
//! - [`Request`] et [`Reply`] : chaque message, à l'octet, encodé et
//!   décodé strictement ;
//! - [`Client`] : ce qu'un programme appelle (ouvrir, lister, lire,
//!   écrire, créer, renommer, supprimer, métadonnées, synchroniser), au-
//!   dessus d'un [`Link`] de quelques lignes que le programme réalise.
//!
//! Chaque côté tient l'autre pour **hostile** : le service refuse toute
//! demande qui n'est pas exacte, le client vérifie chaque mot d'une
//! réponse avant d'en rendre quoi que ce soit, et aucune de ses boucles ne
//! dépend de la bonne foi du service.
//!
//! Un client ne nomme jamais un objet hors du sous-arbre que sa capacité
//! désigne : un chemin est relatif à ce sous-arbre, ne commence pas par
//! `/` et ne contient ni `.` ni `..` ([`valid_path`]).
//!
//! La description mot par mot est dans `docs/design/protocole-fichiers.md`.
#![no_std]
#![deny(unsafe_code)]

mod client;
mod path;
mod secours;
mod wipe;
mod wire;

pub use client::{
    Client, Entry, Error, Link, Opened, REPLACE_PATH_MAX, REPLACE_SUFFIX, Staged, TREE_PREFIX,
};
pub use path::{components, split_last, valid_name, valid_path};
pub use secours::{RECOVERY_TEXT_LEN, parse_recovery, recovery_text};
pub use wipe::{WipeOnFree, wipe, wipe_raw};
pub use wire::{Expect, Hidden, KeyState, Old, Reply, Request, is_key_request};

/// Longueur d'une phrase, au plus (deux tiennent dans un message).
pub const PHRASE_MAX: usize = DATA_MAX / 2;
/// Longueur d'une clé de secours.
pub const RECOVERY_LEN: usize = 32;

/// Étiquette du protocole dans le mot `info` d'un message : `SFS1`.
pub const LABEL: u32 = 0x5346_5331;
/// Octets de données d'un message, au plus (ceux d'un message de Basalte).
pub const DATA_MAX: usize = 256;
/// Longueur d'un chemin, au plus.
pub const PATH_MAX: usize = 255;
/// Longueur d'un nom, au plus (celle du format d'Ardoise).
pub const NAME_MAX: usize = 255;
/// Poignées ouvertes par client, au plus.
pub const HANDLES_MAX: usize = 16;

/// Les quatre mots d'un message de Basalte.
pub type Words = [u64; 4];

/// Genre d'un objet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Fichier.
    File,
    /// Dossier.
    Directory,
    /// Lien symbolique d'un volume étranger : une donnée, que le service
    /// ne suit jamais ; sa cible se lit par `ReadLink`.
    Link,
    /// Ni fichier, ni dossier, ni lien (périphérique, tube…) : listé,
    /// jamais ouvert.
    Other,
}

impl Kind {
    /// Code dans un message.
    #[must_use]
    pub const fn code(self) -> u64 {
        match self {
            Self::File => 1,
            Self::Directory => 2,
            Self::Link => 3,
            Self::Other => 4,
        }
    }

    /// Genre d'un code ; `None` s'il est inconnu.
    #[must_use]
    pub const fn from_code(code: u64) -> Option<Self> {
        match code {
            1 => Some(Self::File),
            2 => Some(Self::Directory),
            3 => Some(Self::Link),
            4 => Some(Self::Other),
            _ => None,
        }
    }
}

/// Poignée d'un fichier ou d'un dossier ouvert : un nombre non nul choisi
/// par le service, qui ne vaut que pour le client qui l'a reçu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle(u32);

impl Handle {
    /// La poignée `raw` ; `None` pour 0.
    #[must_use]
    pub const fn new(raw: u32) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    /// Le nombre.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// La poignée d'un mot de message ; `None` pour 0 ou au-delà de 32 bits.
    pub(crate) fn from_word(word: u64) -> Option<Self> {
        Self::new(u32::try_from(word).ok()?)
    }
}

/// Métadonnées d'un objet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// Genre.
    pub kind: Kind,
    /// Octets (fichier) ou entrées (dossier).
    pub size: u64,
    /// Création (ns depuis 1970, UTC) ; `None` : inconnue, ou réponse non
    /// datée (0.20.0). Jamais inventée : 0 sur le fil.
    pub created: Option<u64>,
    /// Dernière modification, de même.
    pub modified: Option<u64>,
}

/// Une heure du fil : 0 est inconnue.
pub(crate) const fn time_word(time: Option<u64>) -> u64 {
    match time {
        Some(t) => t,
        None => 0,
    }
}

/// L'heure que porte un mot du fil.
pub(crate) const fn word_time(word: u64) -> Option<u64> {
    if word == 0 { None } else { Some(word) }
}

/// Espace du volume vu par un client (opération 22, 0.20.0), en octets
/// et en objets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// Taille du volume.
    pub total: u64,
    /// Octets que le volume peut encore recevoir de ce client (réserve et
    /// place gardée des autres déduites) ; 0 en lecture seule.
    pub free: u64,
    /// Quota d'octets du compte du client ; `u64::MAX` : sans quota.
    pub limit: u64,
    /// Octets comptés à ce compte (au bloc de 4 Kio, métadonnées
    /// comprises).
    pub used: u64,
    /// Quota de fichiers et dossiers ; `u64::MAX` : sans quota.
    pub objects_limit: u64,
    /// Fichiers et dossiers comptés à ce compte.
    pub objects: u64,
}

impl Space {
    /// Octets que ce client peut encore écrire : le moindre de la place
    /// du volume et de ce que laisse son quota.
    #[must_use]
    pub const fn available(&self) -> u64 {
        let quota = self.limit.saturating_sub(self.used);
        if quota < self.free { quota } else { self.free }
    }
}

/// Octets d'une copie côté service par message, au plus (opération 23).
pub const COPY_MAX: u32 = 1 << 20;

/// Drapeaux d'une ouverture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFlags(u8);

impl OpenFlags {
    /// Lecture d'un fichier existant.
    pub const READ: Self = Self(0);
    /// Créer le fichier s'il manque (avec [`Self::WRITE`]).
    pub const CREATE: Self = Self(1);
    /// Avec [`Self::CREATE`] : refuser un nom déjà pris.
    pub const EXCLUSIVE: Self = Self(2);
    /// Vider le fichier (avec [`Self::WRITE`]).
    pub const TRUNCATE: Self = Self(4);
    /// Ouvrir un dossier, pour le lister ; seul.
    pub const DIRECTORY: Self = Self(8);
    /// Écrire dans le fichier.
    pub const WRITE: Self = Self(16);

    /// Tous les bits connus.
    const ALL: u8 = 31;

    /// Les drapeaux de `self` et de `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// `self` porte-t-il tous les drapeaux de `other` ?
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Les bits.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Une combinaison qui a un sens : un dossier s'ouvre seul, créer et
    /// vider demandent d'écrire, l'exclusivité demande de créer.
    #[must_use]
    pub const fn coherent(self) -> bool {
        if self.0 & !Self::ALL != 0 {
            return false;
        }
        if self.contains(Self::DIRECTORY) {
            return self.0 == Self::DIRECTORY.0;
        }
        let writes = self.contains(Self::WRITE);
        let creates = self.contains(Self::CREATE);
        (writes || !(creates || self.contains(Self::TRUNCATE)))
            && (creates || !self.contains(Self::EXCLUSIVE))
    }

    /// Les drapeaux d'un mot de message ; `None` s'ils sont inconnus ou
    /// incohérents.
    pub(crate) fn from_word(word: u64) -> Option<Self> {
        let flags = Self(u8::try_from(word).ok()?);
        flags.coherent().then_some(flags)
    }
}

/// Refus du service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Demande mal formée : opération inconnue, mot inutilisé non nul,
    /// drapeaux incohérents, longueur hors bornes.
    BadRequest,
    /// Poignée nulle, inconnue, fermée, ou d'avant une relance du service.
    BadHandle,
    /// Objet ou nom absent.
    NotFound,
    /// Le nom existe déjà.
    Exists,
    /// Un dossier était attendu.
    NotADirectory,
    /// Un fichier était attendu.
    NotAFile,
    /// Le dossier n'est pas vide.
    NotEmpty,
    /// Nom ou chemin invalide.
    InvalidName,
    /// Le volume n'a plus la place.
    NoSpace,
    /// Le quota du domaine serait dépassé.
    QuotaExceeded,
    /// Le volume est en lecture seule.
    ReadOnly,
    /// Au-delà des limites du format, ou d'un décalage de 64 bits.
    TooLarge,
    /// Le client tient déjà [`HANDLES_MAX`] poignées.
    TooManyHandles,
    /// Ce client n'a pas ce droit : aucun sous-arbre ne lui est donné, ou
    /// il est en lecture seule, ou la poignée n'est pas ouverte en
    /// écriture.
    Denied,
    /// Le volume est abîmé à cet endroit ; le reste ne l'est pas.
    Corrupted,
    /// Le périphérique a échoué.
    Io,
    /// Travail ou mémoire plafonnés : la demande coûterait trop.
    Limit,
    /// Déplacement refusé : un dossier dans son propre sous-arbre, ou vers
    /// un autre domaine de quota.
    InvalidMove,
    /// Un lien symbolique était attendu.
    NotALink,
    /// Le volume (étranger) porte ce que le service ne sait pas lire :
    /// fonctionnalité inconnue, chiffrement, journal à rejouer.
    Unsupported,
    /// Le contenu est chiffré et le volume verrouillé (0.19.0) : rien ne
    /// s'en lit ni ne s'y écrit avant [`Request::Unlock`].
    Locked,
    /// La phrase ou la clé de secours n'ouvre rien.
    BadSecret,
    /// Le service n'a pas d'aléa : rien de chiffré ne s'écrit.
    NoEntropy,
    /// Un contenu chiffré ne s'authentifie pas : refusé, rien n'en est
    /// rendu.
    Integrity,
    /// Une opération de clés dont le périphérique n'a pas confirmé l'issue
    /// (0.22.0) : au démarrage suivant, l'ancien secret ou le nouveau
    /// ouvrira. Garder les deux. Une rotation répond [`Old::Unsettled`]. Le
    /// service ne sert plus qu'en lecture.
    Unsettled,
}

impl Status {
    /// Code dans un message (jamais 0, qui dit « fait »).
    #[must_use]
    pub const fn code(self) -> u64 {
        match self {
            Self::BadRequest => 1,
            Self::BadHandle => 2,
            Self::NotFound => 3,
            Self::Exists => 4,
            Self::NotADirectory => 5,
            Self::NotAFile => 6,
            Self::NotEmpty => 7,
            Self::InvalidName => 8,
            Self::NoSpace => 9,
            Self::QuotaExceeded => 10,
            Self::ReadOnly => 11,
            Self::TooLarge => 12,
            Self::TooManyHandles => 13,
            Self::Denied => 14,
            Self::Corrupted => 15,
            Self::Io => 16,
            Self::Limit => 17,
            Self::InvalidMove => 18,
            Self::NotALink => 19,
            Self::Unsupported => 20,
            Self::Locked => 21,
            Self::BadSecret => 22,
            Self::NoEntropy => 23,
            Self::Integrity => 24,
            Self::Unsettled => 25,
        }
    }

    /// Refus d'un code ; `None` s'il est inconnu (ou 0).
    #[must_use]
    pub const fn from_code(code: u64) -> Option<Self> {
        Some(match code {
            1 => Self::BadRequest,
            2 => Self::BadHandle,
            3 => Self::NotFound,
            4 => Self::Exists,
            5 => Self::NotADirectory,
            6 => Self::NotAFile,
            7 => Self::NotEmpty,
            8 => Self::InvalidName,
            9 => Self::NoSpace,
            10 => Self::QuotaExceeded,
            11 => Self::ReadOnly,
            12 => Self::TooLarge,
            13 => Self::TooManyHandles,
            14 => Self::Denied,
            15 => Self::Corrupted,
            16 => Self::Io,
            17 => Self::Limit,
            18 => Self::InvalidMove,
            19 => Self::NotALink,
            20 => Self::Unsupported,
            21 => Self::Locked,
            22 => Self::BadSecret,
            23 => Self::NoEntropy,
            24 => Self::Integrity,
            25 => Self::Unsettled,
            _ => return None,
        })
    }
}
