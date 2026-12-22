//! Vérification en ligne (`scrub`) : relit toute la génération validée par
//! pas bornés, vérifie chaque somme, répare les copies du superbloc
//! courant et rapporte le reste.

use alloc::vec::Vec;

use ardoise_format::{BITMAP_BITS, FormatError, NodeContent, Superblock};

use crate::fs::corrupt;
use crate::write::FsWriter;
use crate::{BlockDeviceMut, Budget, Error};

/// Blocs lus par [`FsWriter::scrub_step`], au plus.
pub const SCRUB_STEP_BLOCKS: u64 = 1024;
/// Erreurs rapportées par pas, au plus.
const STEP_ERRORS: usize = 64;

/// Où la vérification en est. La valeur par défaut la commence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrubCursor {
    /// 0 superblocs, 1 carte d'espace, 2 objets, 3 fini.
    stage: u8,
    /// Feuille de la carte ou identifiant d'objet.
    index: u64,
    /// Premier bloc logique non vérifié du fichier courant.
    logical: u64,
    /// Borne basse de la prochaine feuille du dossier courant.
    name: Vec<u8>,
}

impl ScrubCursor {
    fn next(&mut self) {
        self.index = self.index.saturating_add(1);
        self.logical = 0;
        self.name.clear();
    }
}

/// Ce qu'un pas de vérification a fait.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrubStep {
    /// Tout le volume a été relu.
    pub done: bool,
    /// Blocs lus par ce pas.
    pub blocks_read: u64,
    /// Copies du superbloc courant réécrites.
    pub repaired: u8,
    /// Erreurs trouvées (au plus 64 par pas).
    pub errors: Vec<Error>,
    /// D'autres erreurs ont été tues.
    pub truncated: bool,
}

impl<D: BlockDeviceMut> FsWriter<D> {
    /// Avance la vérification de la génération validée d'au plus
    /// [`SCRUB_STEP_BLOCKS`] blocs lus, à reprendre avec le même curseur
    /// jusqu'à `done`. Une copie du superbloc courant absente ou abîmée
    /// est réécrite (sauf en lecture seule) ; toute autre faute est
    /// rapportée, l'objet atteint passé, et la vérification continue.
    pub fn scrub_step(&mut self, cursor: &mut ScrubCursor) -> ScrubStep {
        let mut step = ScrubStep::default();
        let mut budget = Budget::new(SCRUB_STEP_BLOCKS);
        while !step.done {
            let r = match cursor.stage {
                0 => self.scrub_superblocks(&mut step, &mut budget),
                1 => self.scrub_map(cursor, &mut budget),
                2 => self.scrub_object(cursor, &mut step, &mut budget),
                _ => {
                    step.done = true;
                    Ok(())
                }
            };
            match r {
                Ok(()) if cursor.stage == 0 => cursor.stage = 1,
                Ok(()) => {}
                Err(Error::WorkLimit) => break,
                Err(e) => {
                    report(&mut step, e);
                    if cursor.stage == 0 {
                        cursor.stage = 1;
                    } else {
                        cursor.next();
                    }
                }
            }
        }
        step.blocks_read = budget.used();
        step
    }

    fn scrub_superblocks(
        &mut self,
        step: &mut ScrubStep,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        for mirror in [false, true] {
            let copy = Superblock {
                mirror,
                ..self.fs.sb
            };
            let at = copy.location();
            let want = copy.encode()?;
            // Premier travail d'un pas : le budget est entier, la lecture
            // n'échoue que par le disque ou par son contenu.
            if self.fs.read_raw(at, budget).is_ok_and(|have| have == want) {
                continue;
            }
            if self.read_only {
                report(step, corrupt(at, 0)(FormatError::BadSuperblockChecksum));
                continue;
            }
            // L'autre copie reste valide si cette écriture est coupée.
            let dev = &mut self.fs.dev;
            if dev.write_block(at, &want).is_err() || dev.flush().is_err() {
                self.read_only = true;
                return Err(Error::Io);
            }
            step.repaired = step.repaired.saturating_add(1);
        }
        Ok(())
    }

    fn scrub_map(&self, c: &mut ScrubCursor, budget: &mut Budget) -> Result<(), Error> {
        if c.index >= self.fs.sb.total_blocks.div_ceil(BITMAP_BITS) {
            c.stage = 2;
            c.index = 0;
            return Ok(());
        }
        self.fs.map_leaf(c.index, budget)?;
        c.index = c.index.saturating_add(1);
        Ok(())
    }

    /// Vérifie une étendue ou une feuille de dossier de plus.
    fn scrub_object(
        &self,
        c: &mut ScrubCursor,
        step: &mut ScrubStep,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        let Some((id, ptr)) = self.fs.object_from(c.index, budget)? else {
            c.stage = 3;
            return Ok(());
        };
        if id != c.index {
            c.next();
            c.index = id;
        }
        let node = self.fs.node_at(&ptr, id, budget)?;
        match &node.content {
            NodeContent::Inline(_) | NodeContent::Directory(None) => c.next(),
            NodeContent::Directory(Some(root)) => {
                match self.fs.dir_descend(id, root, &c.name, budget)?.1 {
                    Some(upper) => c.name = upper,
                    None => c.next(),
                }
            }
            NodeContent::Extents(_) | NodeContent::ExtentTree(_) => {
                let Some(e) = self.fs.next_extent(&node, c.logical, budget)? else {
                    c.next();
                    return Ok(());
                };
                match self.fs.read_raw_extent(&e, id, budget) {
                    Err(Error::WorkLimit) => return Err(Error::WorkLimit),
                    Err(err) => report(step, err),
                    Ok(_) => {}
                }
                c.logical = e.logical_end();
            }
        }
        Ok(())
    }
}

fn report(step: &mut ScrubStep, e: Error) {
    if step.errors.len() < STEP_ERRORS {
        step.errors.push(e);
    } else {
        step.truncated = true;
    }
}
