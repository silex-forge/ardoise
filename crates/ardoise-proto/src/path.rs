//! Noms et chemins d'un client.

use crate::{NAME_MAX, PATH_MAX};

/// Un nom d'entrée : 1 à 255 octets, UTF-8 valide, sans `/` ni NUL,
/// différent de `.` et de `..` (la règle du format d'Ardoise).
#[must_use]
pub fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name != b"."
        && name != b".."
        && !name.iter().any(|&b| b == b'/' || b == 0)
        && core::str::from_utf8(name).is_ok()
}

/// Un chemin relatif au sous-arbre du client : au plus 255 octets, des
/// noms valides séparés par un seul `/`, sans `/` en tête ni en queue. Le
/// chemin vide désigne le sous-arbre lui-même. Aucun chemin ne remonte.
#[must_use]
pub fn valid_path(path: &[u8]) -> bool {
    path.len() <= PATH_MAX && (path.is_empty() || path.split(|&b| b == b'/').all(valid_name))
}

/// Les noms d'un chemin valide, du sous-arbre vers l'objet ; aucun pour le
/// chemin vide.
pub fn components(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|&b| b == b'/').filter(|name| !name.is_empty())
}

/// Le chemin du dossier parent et le dernier nom ; `None` pour le chemin
/// vide, qui n'a pas de nom.
#[must_use]
pub fn split_last(path: &[u8]) -> Option<(&[u8], &[u8])> {
    if path.is_empty() {
        return None;
    }
    match path.iter().rposition(|&b| b == b'/') {
        Some(slash) => Some((path.get(..slash)?, path.get(slash.checked_add(1)?..)?)),
        None => Some((&[], path)),
    }
}
