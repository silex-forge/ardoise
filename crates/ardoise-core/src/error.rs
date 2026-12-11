//! Erreurs du cœur.

use ardoise_format::FormatError;

/// Erreur d'une opération du cœur.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Le périphérique a échoué.
    Io,
    /// Aucune des quatre copies du superbloc n'est valide.
    NoValidSuperblock,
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
}
