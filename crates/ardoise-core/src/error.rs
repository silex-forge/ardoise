//! Erreurs du cœur.

use ardoise_format::FormatError;

/// Erreur d'une opération du cœur.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Le périphérique a échoué.
    Io,
    /// Aucune copie du superbloc n'est valide.
    NoValidSuperblock,
    /// Une copie du superbloc, à somme et signature justes, est d'une autre
    /// version du format ou porte une fonction incompatible inconnue : le
    /// volume a été écrit par un logiciel plus récent, et se replier sur une
    /// génération plus ancienne perdrait ce qu'il a validé.
    Unsupported,
    /// Un bloc ne respecte pas le format : l'objet concerné est illisible,
    /// le reste du volume ne l'est pas.
    Corrupted {
        /// Bloc fautif.
        block: u64,
        /// Objet concerné (0 : métadonnées du volume).
        object: u64,
        /// Règle violée.
        reason: FormatError,
    },
    /// Objet ou nom absent.
    NotFound,
    /// Un dossier était attendu.
    NotADirectory,
    /// Un fichier était attendu.
    NotAFile,
    /// Nom ou chemin invalide (`.`, `..`, NUL, longueur…).
    InvalidName,
    /// Budget de blocs lus épuisé.
    WorkLimit,
    /// Plafond de mémoire d'une vérification complète atteint.
    MemoryLimit,
    /// Le nom existe déjà (création exclusive, `rename` sans remplacement).
    Exists,
    /// Le dossier n'est pas vide.
    NotEmpty,
    /// Le volume n'a plus la place (hors réserve, sauf pour une
    /// suppression), ou plus de plage libre assez longue pour une étendue.
    NoSpace,
    /// Le domaine de quota dépasserait sa limite : l'opération est sans
    /// effet.
    QuotaExceeded,
    /// Le volume est en lecture seule : échec d'écriture ou de vidage,
    /// disque qui ne promet pas la durabilité, fonction inconnue
    /// compatible en lecture seule, ou dernière génération atteinte.
    ReadOnly,
    /// Un dossier ne change pas de domaine de quota par `rename`.
    CrossDomain,
    /// Un dossier ne se déplace pas dans son propre sous-arbre.
    InvalidMove,
    /// Fichier, dossier ou table au-delà des limites du format.
    TooLarge,
    /// Lot de plus de 64 opérations ou portant sur plus de 4 dossiers.
    BatchTooLarge,
    /// Domaine de quota inconnu, ou réglage refusé pour ce domaine.
    UnknownDomain,
    /// Trop de modifications en attente en mémoire : valider (`sync`)
    /// puis reprendre.
    PendingLimit,
    /// Le contenu est chiffré et le volume n'est pas déverrouillé
    /// (0.19.0) : lire, écrire, créer y attendent `unlock` ; lister,
    /// consulter et supprimer restent permis.
    Locked,
    /// La source d'aléa refuse : aucune écriture chiffrée ni aucune clé
    /// sans elle, jamais un nonce faible (0.19.0).
    NoEntropy,
    /// Un contenu chiffré ne s'authentifie pas : modifié, déplacé ou
    /// rejoué sous une autre clé (0.19.0). Rien n'en est rendu.
    Integrity {
        /// Objet dont le contenu est refusé.
        object: u64,
    },
    /// Aucun emplacement ne s'ouvre avec ce secret (0.19.0).
    BadSecret,
    /// Une opération de clés dont le périphérique n'a pas confirmé l'issue
    /// (0.22.0) : sa génération est écrite, le vidage qui la ferait tenir
    /// est refusé, ou sa place ne se relit pas. Au démarrage suivant,
    /// l'ancien secret ou le nouveau ouvrira : garder les deux. Rendue par
    /// le changement de phrase ; une rotation rend [`crate::Old::Unsettled`]
    /// avec sa clé de secours.
    Unsettled,
    /// Le volume ne chiffre pas (pas de table des clés) : l'opération sur
    /// les clés n'a pas d'objet.
    NotEncrypted,
}

/// Une structure qui ne s'encode pas (bogue : ne doit jamais arriver).
impl From<FormatError> for Error {
    fn from(reason: FormatError) -> Self {
        Self::Corrupted {
            block: 0,
            object: 0,
            reason,
        }
    }
}
