//! Noms d'entrées de dossier (conception 5.10) ; noms chiffrés (5.13,
//! 0.21.0).

use crate::{FormatError, MAX_NAME_LEN, MAX_SEALED_NAME_LEN, NAME_PAD, SEALED_NAME_OVERHEAD};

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

/// Longueur stockée du nom clair de `len` octets dans un dossier aux noms
/// chiffrés : hachage (16) ‖ nonce (24) ‖ nom rempli de zéros au multiple
/// de 32 (32 à 256) ‖ étiquette (16), soit 88 à 312 octets.
#[must_use]
pub const fn sealed_name_len(len: usize) -> usize {
    let padded = if len == 0 {
        NAME_PAD
    } else {
        len.div_ceil(NAME_PAD).saturating_mul(NAME_PAD)
    };
    SEALED_NAME_OVERHEAD.saturating_add(padded)
}

/// Vérifie la forme d'un nom stocké chiffré, sans clé : une longueur que
/// [`sealed_name_len`] peut rendre. Le reste (étiquette, nom clair) ne se
/// vérifie qu'avec la clé.
pub fn validate_sealed_name(name: &[u8]) -> Result<(), FormatError> {
    let len = name.len();
    if len < sealed_name_len(1)
        || len > MAX_SEALED_NAME_LEN
        || !len
            .saturating_sub(SEALED_NAME_OVERHEAD)
            .is_multiple_of(NAME_PAD)
    {
        return Err(FormatError::BadName);
    }
    Ok(())
}

/// Un nom stocké, clair ou chiffré : ce qu'un nœud de dossier accepte sans
/// connaître son dossier. Le dossier dit lequel des deux il doit être
/// ([`validate_stored_name`]).
pub fn validate_any_name(name: &[u8]) -> Result<(), FormatError> {
    validate_name(name).or_else(|_| validate_sealed_name(name))
}

/// Vérifie un nom stocké dans un dossier aux noms chiffrés (`sealed`) ou
/// en clair.
pub fn validate_stored_name(name: &[u8], sealed: bool) -> Result<(), FormatError> {
    if sealed {
        validate_sealed_name(name)
    } else {
        validate_name(name)
    }
}
