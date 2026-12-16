//! Le générateur déterministe de Grès (`gres_essai::Rng`, xorshift64*),
//! et deux commodités du fuzzing d'Ardoise.

pub use gres_essai::Rng;

/// Ce que le fuzzing d'Ardoise demande en plus au générateur.
pub trait RngExt {
    /// Vrai une fois sur `n` (toujours si `n` vaut 0).
    fn one_in(&mut self, n: u64) -> bool;
    /// `len` octets.
    fn bytes(&mut self, len: usize) -> Vec<u8>;
}

impl RngExt for Rng {
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        self.fill(&mut bytes);
        bytes
    }
}
