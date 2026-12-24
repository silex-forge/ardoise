//! Réparations hors ligne (0.21.8) : retirer une entrée que la lecture
//! refuse, libérer un objet que plus rien ne nomme. Le service n'offre ni
//! l'une ni l'autre à ses clients : c'est l'outil de l'hôte qui s'en sert.

use alloc::vec::Vec;

use ardoise_format::{FIRST_USER_OBJECT, FormatError, ObjectKind};

use super::FsWriter;
use crate::fs::corrupt;
use crate::{BlockDeviceMut, Budget, Error};

impl<D: BlockDeviceMut> FsWriter<D> {
    /// Retire de `dir` la seule entrée `name`, **sans toucher l'objet
    /// qu'elle désigne** et sans rien exiger de lui (0.21.8). C'est l'outil
    /// de réparation d'une entrée que la lecture refuse (objet falsifié
    /// hors ligne, d'un autre parent, d'un autre genre) : ni la
    /// suppression ni le remplacement ordinaires n'en viennent à bout,
    /// puisqu'ils la refusent aussi. L'objet, s'il existe et que plus
    /// rien ne le nomme, reste compté à son domaine et `check` le dit
    /// orphelin. Hors ligne seulement : le service ne l'offre à personne.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::Locked`] (noms scellés, sans clé)…
    pub fn detach(&mut self, dir: u64, name: &[u8], budget: &mut Budget) -> Result<(), Error> {
        self.atomically(|w| {
            let e = w.find_raw(dir, name, budget)?.ok_or(Error::NotFound)?;
            w.dir_set(dir, &e.name, None, budget).map(|_| ())
        })
    }

    /// Libère l'objet **orphelin** `id` — un objet que plus aucune entrée
    /// de son dossier parent ne désigne, tel que le laisse
    /// [`FsWriter::detach`] ou une falsification — et, si c'est un
    /// dossier, tout ce qu'il contient : sa place et son compte reviennent
    /// à son domaine (troisième relecture de la 0.21.8, m7). Refusé si son
    /// parent le nomme encore ([`Error::Exists`]) : ce n'est pas un
    /// orphelin, `remove` s'en charge. Un dossier aux noms scellés demande
    /// la clé. Hors ligne seulement.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::Exists`], [`Error::Locked`]…
    pub fn reclaim(&mut self, id: u64, budget: &mut Budget) -> Result<(), Error> {
        if id < FIRST_USER_OBJECT {
            return Err(Error::InvalidMove);
        }
        let node = self.stat(id, budget)?;
        // Son parent le nomme-t-il encore ? Une entrée d'un autre dossier
        // ne compte pas : la lecture la refuse déjà (`BadParent`).
        if self
            .stat(node.parent, budget)
            .is_ok_and(|p| p.kind == ObjectKind::Directory)
        {
            let mut after: Option<Vec<u8>> = None;
            loop {
                let page = self.list_unvouched(node.parent, after.as_deref(), 64, budget)?;
                if page.iter().any(|e| e.object == id) {
                    return Err(Error::Exists);
                }
                match page.last() {
                    Some(last) if page.len() == 64 => after = Some(last.name.clone()),
                    _ => break,
                }
            }
        }
        self.atomically(|w| {
            // Des feuilles vers lui : au plus deux pas par objet du volume.
            let mut steps = w.objects_bound().saturating_mul(2);
            let mut stack = alloc::vec![id];
            while let Some(&top) = stack.last() {
                steps = steps
                    .checked_sub(1)
                    .ok_or_else(|| corrupt(0, top)(FormatError::BadParent))?;
                let first = match w.stat(top, budget)?.kind {
                    ObjectKind::Directory => w.list(top, None, 1, budget)?.pop(),
                    _ => None,
                };
                match first {
                    Some(e) if e.kind == ObjectKind::Directory => stack.push(e.object),
                    Some(e) => w.remove_raw(top, &e.name, budget)?,
                    None => {
                        stack.pop();
                        match stack.last() {
                            // Un sous-dossier vidé : retiré par son nom.
                            // Il est forcément la première entrée de
                            // `up` : on n'empile jamais que la première,
                            // et rien n'est retiré de `up` entre-temps.
                            Some(&up) => {
                                let name = w
                                    .list(up, None, 1, budget)?
                                    .pop()
                                    .filter(|e| e.object == top)
                                    .ok_or_else(|| corrupt(0, top)(FormatError::BadParent))?
                                    .name;
                                w.remove_raw(up, &name, budget)?;
                            }
                            // L'orphelin lui-même : aucun nom à retirer.
                            None => w.drop_object(top, budget)?,
                        }
                    }
                }
            }
            Ok(())
        })
    }
}
