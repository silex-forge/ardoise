//! Numéros de version des dossiers (0.21.0, demande 8 de l'explorateur) :
//! la surveillance la plus simple qui tienne. Chaque modification d'une
//! entrée d'un dossier lui donne un numéro neuf ; un explorateur demande le
//! numéro du dossier qu'il montre, à bas coût, et ne le relit que s'il a
//! changé. Pas de flux d'événements, pas de file à vider, pas de mécanisme
//! du noyau : un compteur en mémoire.
//!
//! Les numéros ne se comparent qu'à eux-mêmes. Ils partent de l'heure du
//! premier appel (un service redémarré ne redonne pas les numéros de la
//! fois d'avant, sauf horloge remise en arrière : le client relit alors une
//! fois de trop, jamais une fois de moins tant que l'horloge avance) ; un
//! dossier jamais modifié depuis porte le numéro de base. La table est
//! bornée : pleine, elle se vide et la base change, ce qui fait relire tous
//! les dossiers une fois.

use alloc::collections::BTreeMap;

/// Dossiers suivis au plus avant de repartir d'une base neuve (sous Miri,
/// moins : la même règle, essayée sans 4 096 insertions interprétées).
const MAX_DIRS: usize = if cfg!(miri) { 64 } else { 4096 };

/// Les numéros de version des dossiers modifiés depuis la base.
#[derive(Debug, Default)]
pub(crate) struct Versions {
    map: BTreeMap<u64, u64>,
    base: u64,
    stamp: u64,
}

impl Versions {
    pub(crate) const fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            base: 0,
            stamp: 0,
        }
    }

    /// Premier appel : les numéros partent de l'heure `now` (au moins 1).
    fn start(&mut self, now: u64) {
        if self.stamp == 0 {
            self.stamp = now.max(1);
            self.base = self.stamp;
        }
    }

    fn next(&mut self, now: u64) -> u64 {
        self.start(now);
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.stamp
    }

    /// Une entrée du dossier `dir` a changé.
    pub(crate) fn touch(&mut self, dir: u64, now: u64) {
        let v = self.next(now);
        if self.map.len() >= MAX_DIRS && !self.map.contains_key(&dir) {
            self.map.clear();
            self.base = v;
        }
        self.map.insert(dir, v);
    }

    /// Tout a pu changer (déverrouillage, verrouillage, volume reformaté) :
    /// chaque dossier prend un numéro neuf.
    pub(crate) fn touch_all(&mut self, now: u64) {
        let v = self.next(now);
        self.map.clear();
        self.base = v;
    }

    /// Le numéro du dossier `dir`.
    pub(crate) fn of(&mut self, dir: u64, now: u64) -> u64 {
        self.start(now);
        self.map.get(&dir).copied().unwrap_or(self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_changes_only_with_its_dir() {
        let mut v = Versions::new();
        let (a, b) = (v.of(10, 1_000), v.of(11, 1_000));
        assert_eq!(a, b);
        v.touch(10, 2_000);
        assert_ne!(v.of(10, 3_000), a);
        assert_eq!(v.of(11, 3_000), b);
        let a2 = v.of(10, 3_000);
        v.touch(10, 3_000);
        assert_ne!(v.of(10, 3_000), a2);
        v.touch_all(4_000);
        assert_ne!(v.of(11, 4_000), b);
    }

    #[test]
    fn a_full_table_starts_again_and_changes_every_number() {
        let mut v = Versions::new();
        for dir in 0..MAX_DIRS as u64 {
            v.touch(dir, 1);
        }
        let before = v.of(5, 1);
        let untouched = v.of(u64::MAX, 1);
        v.touch(u64::MAX - 1, 1);
        assert_ne!(v.of(5, 1), before);
        assert_ne!(v.of(u64::MAX, 1), untouched);
        assert!(v.map.len() <= MAX_DIRS);
    }
}
