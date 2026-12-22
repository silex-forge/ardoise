//! La clé de secours sous forme de texte (0.19.0) : 64 chiffres
//! hexadécimaux en 16 groupes de 4 séparés par `-`, à recopier à la main.
//! La relecture tolère les minuscules et majuscules, les tirets et les
//! espaces, rien d'autre.

use crate::RECOVERY_LEN;

/// Longueur du texte d'une clé de secours : 64 chiffres et 15 tirets.
pub const RECOVERY_TEXT_LEN: usize = RECOVERY_LEN * 2 + RECOVERY_LEN / 2 - 1;

const DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Le texte de la clé `key`.
#[must_use]
pub fn recovery_text(key: &[u8; RECOVERY_LEN]) -> [u8; RECOVERY_TEXT_LEN] {
    let mut out = [b'-'; RECOVERY_TEXT_LEN];
    let mut at = 0usize;
    for (i, byte) in key.iter().enumerate() {
        if i > 0 && i % 2 == 0 {
            at = at.saturating_add(1);
        }
        for nibble in [byte >> 4, byte & 0x0F] {
            if let (Some(o), Some(&d)) = (out.get_mut(at), DIGITS.get(usize::from(nibble))) {
                *o = d;
            }
            at = at.saturating_add(1);
        }
    }
    out
}

/// La clé que porte `text` ; `None` s'il n'en porte pas exactement une.
#[must_use]
pub fn parse_recovery(text: &[u8]) -> Option<[u8; RECOVERY_LEN]> {
    let mut out = [0u8; RECOVERY_LEN];
    let mut n = 0usize;
    for &c in text {
        let v = match c {
            b'0'..=b'9' => c.wrapping_sub(b'0'),
            b'a'..=b'f' => c.wrapping_sub(b'a').wrapping_add(10),
            b'A'..=b'F' => c.wrapping_sub(b'A').wrapping_add(10),
            b'-' | b' ' => continue,
            _ => return None,
        };
        let byte = out.get_mut(n / 2)?;
        *byte = if n.is_multiple_of(2) {
            v << 4
        } else {
            *byte | v
        };
        n = n.saturating_add(1);
    }
    (n == RECOVERY_LEN * 2).then_some(out)
}
