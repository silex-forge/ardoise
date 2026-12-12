//! Disque simulé pour prouver qu'Ardoise survit à une coupure.
//!
//! [`SimDisk`] tient le journal de toutes les écritures et de tous les
//! vidages. Pour une coupure placée après n'importe quel événement du
//! journal, [`SimDisk::cut_states`] énumère les volumes qu'un vrai disque
//! peut laisser :
//!
//! - toute écriture suivie d'un vidage réussi est arrivée ;
//! - chaque bloc écrit depuis le dernier vidage garde son ancienne valeur
//!   ou prend **l'une quelconque** de ses valeurs en attente : un disque
//!   réordonne librement entre deux vidages, une écriture plus ancienne du
//!   même bloc peut donc l'emporter ;
//! - une écriture en attente peut arriver déchirée : ses `t` premiers
//!   secteurs de 512 octets neufs, le reste ancien (`t` de 1 à 7).
//!
//! Le produit des choix est énuméré en entier tant qu'il tient dans le
//! budget ; au-delà, l'état « tout perdu », l'état « tout arrivé », puis un
//! échantillon déterministe tiré de la graine. Des échecs d'écriture ou de
//! vidage s'injectent au n-ième appel.
//!
//! Outil de développement : il garde tout le journal en mémoire.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod model;
pub mod world;

use alloc::boxed::Box;
use alloc::vec::Vec;

use ardoise_core::{BlockDevice, BlockDeviceMut, IoError, MemDevice};
use ardoise_format::{BLOCK_SIZE, Block};

/// Taille d'un secteur : grain d'une écriture déchirée.
pub const SECTOR: usize = 512;

/// Déchirures d'une écriture : 1 à 7 secteurs neufs sur 8.
const TEARS: usize = BLOCK_SIZE / SECTOR - 1;

/// Un événement du journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Écriture réussie d'un bloc.
    Write {
        /// Numéro du bloc.
        index: u64,
        /// Contenu écrit.
        data: Box<Block>,
    },
    /// Vidage réussi : tout ce qui précède est durable.
    Flush,
}

/// Bornes de l'exploration d'une coupure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Au plus ce nombre d'états mêlés (au moins un : « tout perdu »).
    pub max_choices: usize,
    /// Ajouter les écritures déchirées (7 états par valeur en attente).
    pub torn: bool,
    /// Graine de l'échantillon quand les choix dépassent le budget.
    pub seed: u64,
}

/// Nature d'un état après coupure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutKind {
    /// Chaque bloc en attente est ancien ou l'une de ses valeurs en attente.
    Mixed,
    /// Une seule écriture en attente arrivée déchirée, les autres perdues.
    Torn,
}

/// Un volume possible après une coupure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutState {
    /// Nature de l'état.
    pub kind: CutKind,
    /// Le volume.
    pub image: MemDevice,
}

/// Disque en mémoire qui tient le journal de ses écritures et vidages.
#[derive(Clone, Debug)]
pub struct SimDisk {
    initial: MemDevice,
    current: MemDevice,
    log: Vec<Event>,
    write_calls: u64,
    flush_calls: u64,
    fail_write: Option<u64>,
    fail_flush: Option<u64>,
}

impl SimDisk {
    /// Disque dont le contenu de départ, durable, est `initial`.
    #[must_use]
    pub fn new(initial: MemDevice) -> Self {
        Self {
            current: initial.clone(),
            initial,
            log: Vec::new(),
            write_calls: 0,
            flush_calls: 0,
            fail_write: None,
            fail_flush: None,
        }
    }

    /// Le journal, dans l'ordre.
    #[must_use]
    pub fn events(&self) -> &[Event] {
        &self.log
    }

    /// Nombre de coupures possibles : avant le premier événement, puis
    /// après chacun.
    #[must_use]
    pub fn cuts(&self) -> usize {
        self.log.len().saturating_add(1)
    }

    /// Le volume si tout ce qui a été écrit était arrivé.
    #[must_use]
    pub fn current(&self) -> MemDevice {
        self.current.clone()
    }

    /// Le `n`-ième appel à `write_block` (compté depuis zéro, appels en
    /// échec compris) échoue sans rien écrire.
    pub fn fail_write_number(&mut self, n: u64) {
        self.fail_write = Some(n);
    }

    /// Le `n`-ième appel à `flush` (compté depuis zéro) échoue et ne rend
    /// rien durable.
    pub fn fail_flush_number(&mut self, n: u64) {
        self.fail_flush = Some(n);
    }

    /// Les volumes possibles après une coupure placée après les `cut`
    /// premiers événements (`cut` de 0 à `cuts() - 1` ; au-delà, aucun).
    #[must_use]
    pub fn cut_states(&self, cut: usize, limits: Limits) -> CutStates {
        let Some(events) = self.log.get(..cut) else {
            return CutStates::empty();
        };
        let (flushed, pending) = match events.iter().rposition(|e| *e == Event::Flush) {
            Some(i) => events.split_at(i.saturating_add(1)),
            None => events.split_at(0),
        };
        let mut durable = self.initial.clone();
        for e in flushed {
            if let Event::Write { index, data } = e {
                apply(&mut durable, *index, data);
            }
        }
        // Valeurs en attente, regroupées par bloc, sans doublon, dans
        // l'ordre d'écriture.
        let mut groups: Vec<(u64, Vec<Block>)> = Vec::new();
        for e in pending {
            if let Event::Write { index, data } = e {
                match groups.iter_mut().find(|(i, _)| i == index) {
                    Some((_, values)) => {
                        if !values.contains(data) {
                            values.push(**data);
                        }
                    }
                    None => groups.push((*index, alloc::vec![**data])),
                }
            }
        }
        // Produit des choix (aucun, ou l'une des valeurs), plafonné.
        let budget = limits.max_choices.max(1);
        let mut product: usize = 1;
        let mut exhaustive = true;
        for (_, values) in &groups {
            match product.checked_mul(values.len().saturating_add(1)) {
                Some(p) if p <= budget => product = p,
                _ => {
                    exhaustive = false;
                    break;
                }
            }
        }
        let mixed = if exhaustive { product } else { budget };
        let torn = if limits.torn {
            groups.iter().fold(0usize, |n, (_, v)| {
                n.saturating_add(v.len().saturating_mul(TEARS))
            })
        } else {
            0
        };
        CutStates {
            durable,
            groups,
            exhaustive,
            mixed,
            torn,
            next: 0,
            rng: (limits.seed ^ (cut as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1,
        }
    }
}

/// Écrit `data` au bloc `index` s'il existe.
fn apply(image: &mut MemDevice, index: u64, data: &Block) {
    if let Some(b) = image.block_mut(index) {
        *b = *data;
    }
}

impl BlockDevice for SimDisk {
    fn block_count(&self) -> u64 {
        self.current.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.current.read_block(index, buf)
    }
}

impl BlockDeviceMut for SimDisk {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        let call = self.write_calls;
        self.write_calls = self.write_calls.saturating_add(1);
        if self.fail_write == Some(call) {
            return Err(IoError);
        }
        self.current.write_block(index, data)?;
        self.log.push(Event::Write {
            index,
            data: Box::new(*data),
        });
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        let call = self.flush_calls;
        self.flush_calls = self.flush_calls.saturating_add(1);
        if self.fail_flush == Some(call) {
            return Err(IoError);
        }
        self.log.push(Event::Flush);
        Ok(())
    }
}

/// Itérateur des volumes possibles après une coupure.
#[derive(Clone, Debug)]
pub struct CutStates {
    durable: MemDevice,
    groups: Vec<(u64, Vec<Block>)>,
    exhaustive: bool,
    mixed: usize,
    torn: usize,
    next: usize,
    rng: u64,
}

impl CutStates {
    /// Tous les mélanges d'écritures en attente sont-ils énumérés (et non
    /// échantillonnés) ?
    #[must_use]
    pub const fn exhaustive(&self) -> bool {
        self.exhaustive
    }

    fn empty() -> Self {
        Self {
            durable: MemDevice::new(0),
            groups: Vec::new(),
            exhaustive: true,
            mixed: 0,
            torn: 0,
            next: 0,
            rng: 1,
        }
    }

    /// xorshift64* : échantillon reproductible.
    fn random(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Blocs à réécrire pour que chaque bloc en attente prenne son choix
    /// (0 : ancien, k : k-ième valeur en attente).
    fn mixed_patch(&self, choices: &[usize]) -> Vec<(u64, Block)> {
        let chosen = self.groups.iter().zip(choices);
        chosen
            .filter_map(|((index, values), c)| {
                let v = c.checked_sub(1).and_then(|k| values.get(k))?;
                Some((*index, *v))
            })
            .collect()
    }

    /// Choix du `n`-ième état mêlé.
    fn choices(&mut self, n: usize) -> Vec<usize> {
        let radices: Vec<usize> = self
            .groups
            .iter()
            .map(|(_, v)| v.len().saturating_add(1))
            .collect();
        if self.exhaustive {
            // Compteur en base mêlée : le choix du groupe g est un chiffre.
            let mut rest = n;
            radices
                .iter()
                .map(|&r| {
                    let d = rest.checked_rem(r).unwrap_or(0);
                    rest = rest.checked_div(r).unwrap_or(0);
                    d
                })
                .collect()
        } else if n == 0 {
            alloc::vec![0; radices.len()]
        } else if n == 1 {
            radices.iter().map(|r| r.saturating_sub(1)).collect()
        } else {
            radices
                .iter()
                .map(|&r| {
                    let draw = self.random();
                    usize::try_from(draw.checked_rem(r as u64).unwrap_or(0)).unwrap_or(0)
                })
                .collect()
        }
    }

    /// Bloc à réécrire pour que la `n`-ième déchirure soit arrivée, le
    /// reste perdu.
    fn torn_patch(&self, mut n: usize) -> Vec<(u64, Block)> {
        for (index, values) in &self.groups {
            let here = values.len().saturating_mul(TEARS);
            if n < here {
                let value = n.checked_div(TEARS).and_then(|k| values.get(k));
                let sectors = n.checked_rem(TEARS).unwrap_or(0).saturating_add(1);
                let cut = sectors.saturating_mul(SECTOR);
                let mut b = [0u8; BLOCK_SIZE];
                if let Some(value) = value
                    && self.durable.read_block(*index, &mut b).is_ok()
                    && let (Some(dst), Some(src)) = (b.get_mut(..cut), value.get(..cut))
                {
                    dst.copy_from_slice(src);
                    return alloc::vec![(*index, b)];
                }
                break;
            }
            n = n.saturating_sub(here);
        }
        Vec::new()
    }

    /// Nature et blocs à réécrire du prochain état, s'il en reste.
    fn next_patch(&mut self) -> Option<(CutKind, Vec<(u64, Block)>)> {
        let n = self.next;
        if n >= self.mixed.saturating_add(self.torn) {
            return None;
        }
        self.next = n.saturating_add(1);
        if let Some(t) = n.checked_sub(self.mixed) {
            return Some((CutKind::Torn, self.torn_patch(t)));
        }
        let choices = self.choices(n);
        Some((CutKind::Mixed, self.mixed_patch(&choices)))
    }

    /// Présente à `visit` chaque état restant, sans copier le volume : les
    /// blocs de l'état sont écrits sur place, puis remis. Pour les grands
    /// volumes, où une copie par état coûterait trop.
    pub fn visit(mut self, mut visit: impl FnMut(CutKind, &MemDevice)) {
        while let Some((kind, patch)) = self.next_patch() {
            let mut undo = Vec::new();
            for (index, value) in &patch {
                let mut old = [0u8; BLOCK_SIZE];
                if self.durable.read_block(*index, &mut old).is_ok() {
                    undo.push((*index, old));
                    apply(&mut self.durable, *index, value);
                }
            }
            visit(kind, &self.durable);
            for (index, old) in &undo {
                apply(&mut self.durable, *index, old);
            }
        }
    }
}

impl Iterator for CutStates {
    type Item = CutState;

    fn next(&mut self) -> Option<CutState> {
        let (kind, patch) = self.next_patch()?;
        let mut image = self.durable.clone();
        for (index, value) in &patch {
            apply(&mut image, *index, value);
        }
        Some(CutState { kind, image })
    }
}
