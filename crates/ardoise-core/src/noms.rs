//! Noms des dossiers chiffrés (0.21.0, étape 2 de la note du 2026-12-22).
//!
//! L'arbre d'un dossier range des noms **stockés** ; dans un dossier aux
//! noms chiffrés, un nom stocké commence par le hachage à clé du nom clair
//! (voir [`NameKey`]). Ce module traduit les noms clairs du client en noms
//! stockés, au-dessus d'une fonction `page(après, max)` qui rend les
//! entrées stockées d'un dossier, dans l'ordre, de nom strictement
//! supérieur à `après` (toutes si `après` est vide) : la même pour le
//! lecteur et pour l'écrivain, qui y voit ses modifications en attente.
//!
//! Chercher un nom coûte une descente de l'arbre vers son hachage et
//! l'ouverture des quelques entrées de même hachage (une seule hors
//! collision de 128 bits). Lister rend les noms dans l'ordre des
//! hachages : pseudo-aléatoire, mais stable, et repris par le dernier nom
//! clair rendu ; trier pour l'affichage revient au client.

use alloc::vec::Vec;

use ardoise_format::{DirEntry, FormatError, validate_name};

use crate::Error;
use crate::crypt::NameKey;

/// Entrées lues par tour pendant la recherche d'un nom.
const PAGE: usize = 8;

/// L'entrée stockée du nom clair `name`, s'il est dans le dossier.
pub(crate) fn find(
    names: &NameKey,
    name: &[u8],
    mut page: impl FnMut(&[u8], usize) -> Result<Vec<DirEntry>, Error>,
) -> Result<Option<DirEntry>, Error> {
    let hash = names.hash(name)?;
    // Tout nom stocké de ce hachage est plus long que lui, donc plus grand.
    let mut after = hash.to_vec();
    loop {
        let list = page(&after, PAGE)?;
        let full = list.len() >= PAGE;
        for e in list {
            if !e.name.starts_with(&hash) {
                return Ok(None);
            }
            if names.open(&e.name, e.object, e.kind)? == name {
                return Ok(Some(e));
            }
            after = e.name;
        }
        if !full {
            return Ok(None);
        }
    }
}

/// Au plus `max` entrées, noms ouverts, après le nom clair `after`. Un nom
/// `after` qui n'est plus là (retiré entre deux pages) reprend après son
/// hachage : rien n'est perdu, et seule une collision de hachage pourrait
/// rendre une entrée deux fois.
pub(crate) fn list(
    names: &NameKey,
    after: Option<&[u8]>,
    max: usize,
    mut page: impl FnMut(&[u8], usize) -> Result<Vec<DirEntry>, Error>,
) -> Result<Vec<DirEntry>, Error> {
    let cursor = match after {
        None => Vec::new(),
        Some(a) => match find(names, a, &mut page)? {
            Some(e) => e.name,
            None => names.hash(a)?.to_vec(),
        },
    };
    page(&cursor, max)?
        .into_iter()
        .map(|e| {
            let name = names.open(&e.name, e.object, e.kind)?;
            Ok(DirEntry { name, ..e })
        })
        .collect()
}

/// Les entrées d'un dossier aux noms clairs : chaque nom doit être un nom
/// clair valide (un nom de la forme chiffrée n'y a pas sa place).
pub(crate) fn clear(dir: u64, list: Vec<DirEntry>) -> Result<Vec<DirEntry>, Error> {
    if list.iter().any(|e| validate_name(&e.name).is_err()) {
        return Err(Error::Corrupted {
            block: 0,
            object: dir,
            reason: FormatError::BadName,
        });
    }
    Ok(list)
}
