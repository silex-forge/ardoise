//! Blocs de radix (table des objets, carte d'espace) et blocs de bits
//! (conception 5.7). Ces blocs n'ont pas d'en-tête : le pointeur parent
//! porte genre, niveau, naissance et somme.

use crate::{BITMAP_BITS, Block, FormatError, POINTER_SIZE, Pointer, RADIX_BITS, RADIX_FANOUT};

/// Entrée `index` (0 à 127) d'un bloc de radix.
pub fn radix_entry(block: &Block, index: u64) -> Result<Option<Pointer>, FormatError> {
    if index >= RADIX_FANOUT {
        return Err(FormatError::Truncated);
    }
    let start = usize::try_from(index)
        .ok()
        .and_then(|i| i.checked_mul(POINTER_SIZE))
        .ok_or(FormatError::Truncated)?;
    let bytes = block
        .get(start..)
        .and_then(|s| s.first_chunk::<POINTER_SIZE>())
        .ok_or(FormatError::Truncated)?;
    Pointer::decode(bytes)
}

/// Encode un bloc de radix (au plus 128 entrées ; les suivantes sont nulles).
pub fn encode_radix(entries: &[Option<Pointer>]) -> Result<Block, FormatError> {
    let mut b = [0u8; crate::BLOCK_SIZE];
    if entries.len() > b.len() / POINTER_SIZE {
        return Err(FormatError::NodeOverflow);
    }
    for (chunk, e) in b.chunks_exact_mut(POINTER_SIZE).zip(entries) {
        chunk.copy_from_slice(&Pointer::encode(e.as_ref()));
    }
    Ok(b)
}

/// Chiffre de 7 bits de `id` au niveau `level` (0 : le plus faible).
#[must_use]
pub fn radix_digit(id: u64, level: u8) -> u64 {
    id.checked_shr(RADIX_BITS.saturating_mul(u32::from(level)))
        .unwrap_or(0)
        & (RADIX_FANOUT.saturating_sub(1))
}

/// Nombre d'indices couverts par un radix de hauteur `height` (128^h).
#[must_use]
pub fn radix_capacity(height: u8) -> u64 {
    RADIX_FANOUT.saturating_pow(u32::from(height))
}

/// Plus petite hauteur (au moins 1) dont la capacité couvre `n` indices.
#[must_use]
pub fn radix_height_for(n: u64) -> u8 {
    // La capacité sature à `u64::MAX` dès la hauteur 10 : la recherche
    // aboutit toujours.
    (1..=u8::MAX)
        .find(|&h| radix_capacity(h) >= n)
        .unwrap_or(u8::MAX)
}

/// Bit `bit` d'un bloc de la carte (faux au-delà de 32 767).
#[must_use]
pub fn bitmap_get(block: &Block, bit: u64) -> bool {
    if bit >= BITMAP_BITS {
        return false;
    }
    let byte = usize::try_from(bit / 8).ok().and_then(|i| block.get(i));
    byte.is_some_and(|b| b & (1u8 << (bit % 8)) != 0)
}

/// Met le bit `bit` d'un bloc de la carte (sans effet au-delà de 32 767).
pub fn bitmap_set(block: &mut Block, bit: u64, value: bool) {
    if bit >= BITMAP_BITS {
        return;
    }
    let mask = 1u8 << (bit % 8);
    if let Some(b) = usize::try_from(bit / 8).ok().and_then(|i| block.get_mut(i)) {
        if value {
            *b |= mask;
        } else {
            *b &= !mask;
        }
    }
}

/// Met à 1 les bits `[start, end)` d'un bloc de la carte (bornés à 32 768).
pub fn bitmap_set_range(block: &mut Block, start: u64, end: u64) {
    let end = end.min(BITMAP_BITS);
    let mut bit = start;
    while bit < end {
        if bit.is_multiple_of(8) && end.saturating_sub(bit) >= 8 {
            // Octet entier.
            if let Some(b) = usize::try_from(bit / 8).ok().and_then(|i| block.get_mut(i)) {
                *b = 0xFF;
            }
            bit = bit.saturating_add(8);
        } else {
            bitmap_set(block, bit, true);
            bit = bit.saturating_add(1);
        }
    }
}

/// Nombre de bits à 1 d'un bloc de la carte.
#[must_use]
pub fn bitmap_count(block: &Block) -> u64 {
    block.iter().map(|b| u64::from(b.count_ones())).sum()
}
