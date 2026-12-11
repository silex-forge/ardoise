//! Blocs de radix (table des objets, carte d'espace) et blocs de bits
//! (conception 5.7). Chacun porte l'en-tête de 32 octets de 5.6, dont le
//! champ « objet » donne la **position** du bloc dans son arbre : un bloc ne
//! peut se trouver qu'à une seule place d'un seul arbre, et une image qui en
//! ferait un graphe sans cycle partagé (un enfant désigné deux fois) est
//! refusée à la première descente, sans rien mémoriser.

use crate::codec::Writer;
use crate::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, FormatError, HEADER_SIZE, NodeHeader, POINTER_SIZE,
    Pointer, RADIX_FANOUT,
};

/// Entrée `index` (0 à 126) d'un bloc de radix.
pub fn radix_entry(block: &Block, index: u64) -> Result<Option<Pointer>, FormatError> {
    if index >= RADIX_FANOUT {
        return Err(FormatError::Truncated);
    }
    let start = usize::try_from(index)
        .ok()
        .and_then(|i| i.checked_mul(POINTER_SIZE))
        .and_then(|i| i.checked_add(HEADER_SIZE))
        .ok_or(FormatError::Truncated)?;
    let bytes = block
        .get(start..)
        .and_then(|s| s.first_chunk::<POINTER_SIZE>())
        .ok_or(FormatError::Truncated)?;
    Pointer::decode(bytes)
}

/// Genre des enfants d'un bloc de radix de genre `kind` et de niveau `level`.
fn child_kind(kind: BlockKind, level: u8) -> Result<BlockKind, FormatError> {
    Ok(match (kind, level) {
        (BlockKind::ObjectTable, 0) => BlockKind::ObjectNode,
        (BlockKind::ObjectTable, _) => BlockKind::ObjectTable,
        (BlockKind::SpaceMap, 0) => BlockKind::Bitmap,
        (BlockKind::SpaceMap, _) => BlockKind::SpaceMap,
        _ => return Err(FormatError::BadKind),
    })
}

/// Encode un bloc de radix : en-tête (genre, niveau, nombre d'entrées non
/// nulles, position, génération d'écriture) puis au plus 127 entrées.
pub fn encode_radix(
    entries: &[Option<Pointer>],
    kind: BlockKind,
    level: u8,
    position: u64,
    generation: u64,
) -> Result<Block, FormatError> {
    let child = child_kind(kind, level)?;
    if entries.len() as u64 > RADIX_FANOUT {
        return Err(FormatError::NodeOverflow);
    }
    let mut b = [0u8; BLOCK_SIZE];
    let mut count = 0u32;
    for e in entries.iter().flatten() {
        check_entry(e, child, level, generation)?;
        count = count.saturating_add(1);
    }
    if count == 0 {
        return Err(FormatError::BadEntryCount);
    }
    NodeHeader {
        kind,
        level,
        count,
        object: position,
        generation,
    }
    .write(&mut b)?;
    let mut w = Writer::new(&mut b);
    w.skip(HEADER_SIZE)?;
    for e in entries {
        w.put(&Pointer::encode(e.as_ref()))?;
    }
    Ok(b)
}

/// Règles d'une entrée non nulle : genre et niveau de l'enfant, naissance
/// au plus celle du bloc qui la contient.
fn check_entry(
    e: &Pointer,
    child: BlockKind,
    level: u8,
    generation: u64,
) -> Result<(), FormatError> {
    if e.kind != child {
        return Err(FormatError::BadKind);
    }
    if e.level != level.saturating_sub(1) {
        return Err(FormatError::BadLevel);
    }
    if e.birth > generation {
        return Err(FormatError::BadBirth);
    }
    Ok(())
}

/// Vérifie un bloc de radix désigné par `ptr` (somme déjà vérifiée) à la
/// position `position` : en-tête d'accord avec le pointeur (genre, niveau,
/// génération d'écriture = naissance) et la position ; au moins une entrée,
/// nombre d'entrées non nulles exact ; chaque entrée bien formée, du genre
/// et du niveau attendus, née au plus tard avec le bloc.
pub fn check_radix(block: &Block, ptr: &Pointer, position: u64) -> Result<(), FormatError> {
    let h = NodeHeader::read(block)?;
    h.check(ptr, position)?;
    let child = child_kind(ptr.kind, ptr.level)?;
    let mut count = 0u32;
    for i in 0..RADIX_FANOUT {
        if let Some(e) = radix_entry(block, i)? {
            check_entry(&e, child, ptr.level, ptr.birth)?;
            count = count.saturating_add(1);
        }
    }
    if count == 0 || count != h.count {
        return Err(FormatError::BadEntryCount);
    }
    Ok(())
}

/// Chiffre de `id` au niveau `level` (0 : le plus faible), en base 127.
#[must_use]
pub fn radix_digit(id: u64, level: u8) -> u64 {
    let unit = radix_capacity(level);
    // 127^l sature à `u64::MAX` dès l = 10 : le chiffre vaut alors 0.
    if unit == u64::MAX {
        return 0;
    }
    id.checked_div(unit)
        .and_then(|q| q.checked_rem(RADIX_FANOUT))
        .unwrap_or(0)
}

/// Nombre d'indices couverts par un radix de hauteur `height` (127^h,
/// saturé à `u64::MAX`).
#[must_use]
pub fn radix_capacity(height: u8) -> u64 {
    RADIX_FANOUT
        .checked_pow(u32::from(height))
        .unwrap_or(u64::MAX)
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

/// Octet et masque du bit `bit` d'un bloc de bits (`None` au-delà de 32 511).
fn bit_place(bit: u64) -> Option<(usize, u8)> {
    if bit >= BITMAP_BITS {
        return None;
    }
    let byte = usize::try_from(bit / 8).ok()?.checked_add(HEADER_SIZE)?;
    Some((byte, 1u8 << (bit % 8)))
}

/// Bit `bit` d'un bloc de la carte (faux au-delà de 32 511).
#[must_use]
pub fn bitmap_get(block: &Block, bit: u64) -> bool {
    bit_place(bit).is_some_and(|(i, m)| block.get(i).is_some_and(|b| b & m != 0))
}

/// Met le bit `bit` d'un bloc de la carte (sans effet au-delà de 32 511).
pub fn bitmap_set(block: &mut Block, bit: u64, value: bool) {
    if let Some((i, mask)) = bit_place(bit)
        && let Some(b) = block.get_mut(i)
    {
        if value {
            *b |= mask;
        } else {
            *b &= !mask;
        }
    }
}

/// Met à 1 les bits `[start, end)` d'un bloc de la carte (bornés à 32 512).
pub fn bitmap_set_range(block: &mut Block, start: u64, end: u64) {
    let end = end.min(BITMAP_BITS);
    let mut bit = start;
    while bit < end {
        if bit.is_multiple_of(8) && end.saturating_sub(bit) >= 8 {
            // Octet entier.
            if let Some((i, _)) = bit_place(bit)
                && let Some(b) = block.get_mut(i)
            {
                *b = 0xFF;
            }
            bit = bit.saturating_add(8);
        } else {
            bitmap_set(block, bit, true);
            bit = bit.saturating_add(1);
        }
    }
}

/// Nombre de bits à 1 d'un bloc de la carte (en-tête exclu).
#[must_use]
pub fn bitmap_count(block: &Block) -> u64 {
    block
        .get(HEADER_SIZE..)
        .unwrap_or(&[])
        .iter()
        .map(|b| u64::from(b.count_ones()))
        .sum()
}

/// Écrit l'en-tête d'un bloc de bits : feuille `leaf`, nombre de bits à 1,
/// génération d'écriture. Une feuille sans aucun bit à 1 n'existe pas (elle
/// est absente de la carte).
pub fn seal_bitmap(block: &mut Block, leaf: u64, generation: u64) -> Result<(), FormatError> {
    let count = u32::try_from(bitmap_count(block)).map_err(|_| FormatError::BadEntryCount)?;
    if count == 0 {
        return Err(FormatError::BadEntryCount);
    }
    NodeHeader {
        kind: BlockKind::Bitmap,
        level: 0,
        count,
        object: leaf,
        generation,
    }
    .write(block)
}

/// Vérifie un bloc de bits désigné par `ptr` comme feuille `leaf` : en-tête
/// d'accord, nombre de bits à 1 exact et non nul.
pub fn check_bitmap(block: &Block, ptr: &Pointer, leaf: u64) -> Result<(), FormatError> {
    let h = NodeHeader::read(block)?;
    h.check(ptr, leaf)?;
    if h.count == 0 || u64::from(h.count) != bitmap_count(block) {
        return Err(FormatError::BadEntryCount);
    }
    Ok(())
}
