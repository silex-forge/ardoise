//! Budget de travail d'une opération : nombre de blocs qu'elle peut lire.

use crate::Error;

/// Budget de blocs lus : chaque lecture le débite **avant** d'avoir lieu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    remaining: u64,
    used: u64,
}

impl Budget {
    /// Budget de `blocks` lectures.
    #[must_use]
    pub const fn new(blocks: u64) -> Self {
        Self {
            remaining: blocks,
            used: 0,
        }
    }

    /// Débite `n` lectures, ou rend `WorkLimit` sans rien débiter.
    pub fn take(&mut self, n: u64) -> Result<(), Error> {
        self.remaining = self.remaining.checked_sub(n).ok_or(Error::WorkLimit)?;
        self.used = self.used.saturating_add(n);
        Ok(())
    }

    /// Lectures déjà débitées.
    #[must_use]
    pub const fn used(&self) -> u64 {
        self.used
    }

    /// Lectures restantes.
    #[must_use]
    pub const fn remaining(&self) -> u64 {
        self.remaining
    }
}
