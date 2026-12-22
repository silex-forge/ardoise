//! CRC32C (polynôme de Castagnoli), en logiciel.
//!
//! Polynôme réfléchi `0x82F63B78`, valeur initiale `0xFFFF_FFFF`, inversion
//! finale (RFC 3720, annexe B.4). La version rapide avance de 8 octets par
//! pas avec 8 tables calculées à la compilation ; la version bit à bit sert
//! de référence aux tests. L'accélération matérielle (instruction `crc32`
//! de SSE 4.2) viendra avec le noyau (questions ouvertes, QO-5).

/// Polynôme de Castagnoli, forme réfléchie.
pub const POLY: u32 = 0x82F6_3B78;

/// Les 8 tables de l'algorithme « tranche par 8 ».
static TABLES: [[u32; 256]; 8] = make_tables();

// Évaluée à la compilation seulement : un débordement ou un indice hors
// table y serait une erreur de compilation, jamais une panique.
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]
const fn make_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut k = 0;
        while k < 8 {
            crc = if crc & 1 == 1 {
                crc.wrapping_shr(1) ^ POLY
            } else {
                crc.wrapping_shr(1)
            };
            k += 1;
        }
        t[0][i] = crc;
        i += 1;
    }
    let mut j = 1usize;
    while j < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = t[j - 1][i];
            t[j][i] = prev.wrapping_shr(8) ^ t[0][(prev & 0xFF) as usize];
            i += 1;
        }
        j += 1;
    }
    t
}

/// Entrée `i & 0xFF` de la table `n` (`n` < 8, constante à chaque appel).
///
/// Indexation directe : l'indice est masqué sur un octet et les tables en
/// ont 256 entrées, il ne peut pas sortir ; la version par `get` coûtait
/// trois appels par octet, et Miri les interprète un à un.
/// Calcul incrémental : `update` autant de fois que voulu, puis `finish`.
#[derive(Clone, Copy, Debug)]
pub struct Crc32c {
    state: u32,
}

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32c {
    /// Nouveau calcul (état initial `0xFFFF_FFFF`).
    #[must_use]
    pub const fn new() -> Self {
        Self { state: u32::MAX }
    }

    /// Reprend un calcul à l'état brut `state` (sans l'inversion finale) :
    /// pour les formats qui enchaînent des sommes en passant l'état de
    /// l'une comme graine de la suivante (ext4).
    #[must_use]
    pub const fn resume(state: u32) -> Self {
        Self { state }
    }

    /// État brut du calcul : [`Self::finish`] sans l'inversion finale.
    #[must_use]
    pub const fn state(&self) -> u32 {
        self.state
    }

    /// Ajoute des octets.
    ///
    /// La boucle n'appelle aucune fonction (décalages, masques et index
    /// écrits en ligne) : le code optimisé est le même, mais sous Miri, qui
    /// interprète chaque appel, une somme de bloc coûtait une trentaine
    /// d'appels par 8 octets, et c'était le plus gros des essais (0.20.1).
    #[allow(
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::cast_lossless
    )]
    pub fn update(&mut self, data: &[u8]) {
        // Chaque index est masqué à 8 bits : jamais hors d'une table.
        let [t0, t1, t2, t3, t4, t5, t6, t7] = &TABLES;
        let mut crc = self.state;
        let (chunks, rest) = data.as_chunks::<8>();
        for &[a, b, c, d, e, f, g, h] in chunks {
            let lo = (a as u32 | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24) ^ crc;
            crc = t7[(lo & 0xFF) as usize]
                ^ t6[((lo >> 8) & 0xFF) as usize]
                ^ t5[((lo >> 16) & 0xFF) as usize]
                ^ t4[(lo >> 24) as usize]
                ^ t3[e as usize]
                ^ t2[f as usize]
                ^ t1[g as usize]
                ^ t0[h as usize];
        }
        for &b in rest {
            crc = (crc >> 8) ^ t0[((crc ^ b as u32) & 0xFF) as usize];
        }
        self.state = crc;
    }

    /// Somme des octets ajoutés.
    #[must_use]
    pub const fn finish(&self) -> u32 {
        !self.state
    }
}

/// CRC32C d'un tampon, d'un seul tenant.
#[must_use]
pub fn crc32c(data: &[u8]) -> u32 {
    let mut c = Crc32c::new();
    c.update(data);
    c.finish()
}

/// CRC32C bit à bit : lent, sans table ; référence des tests.
#[must_use]
pub fn crc32c_bitwise(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                crc.wrapping_shr(1) ^ POLY
            } else {
                crc.wrapping_shr(1)
            };
        }
    }
    !crc
}
