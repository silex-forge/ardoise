//! Noms d'entrées de dossier (conception 5.10).

use crate::{FormatError, MAX_NAME_LEN};

/// Vérifie un nom : 1 à 255 octets, UTF-8 valide, sans `/` ni NUL,
/// différent de `.` et de `..`.
pub fn validate_name(name: &[u8]) -> Result<(), FormatError> {
    if name.is_empty()
        || name.len() > MAX_NAME_LEN
        || name == b"."
        || name == b".."
        || name.iter().any(|&b| b == b'/' || b == 0)
        || core::str::from_utf8(name).is_err()
    {
        return Err(FormatError::BadName);
    }
    Ok(())
}
