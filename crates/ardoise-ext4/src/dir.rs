//! Dossiers : linéaires, indexés (lus par leurs feuilles), en ligne.

use alloc::vec;
use alloc::vec::Vec;

use ardoise_core::{BlockDevice, Budget};

use crate::{
    Error, Ext4, FLAG_INDEX, FLAG_INLINE, FileType, Inode, chain, le16, le32, spend, split,
};

/// Une entrée de dossier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirEntry<'a> {
    /// Inode désigné.
    pub ino: u32,
    /// Genre annoncé par l'entrée, si le volume le range (`filetype`).
    pub kind: Option<FileType>,
    /// Nom : 1 à 255 octets quelconques, ni `.` ni `..`.
    pub name: &'a [u8],
}

/// Parcourt les entrées rangées dans `region` ; `visit` rend `false` pour
/// arrêter. Rend `false` si le parcours a été arrêté.
fn entries(
    region: &[u8],
    filetype: bool,
    visit: &mut dyn FnMut(DirEntry<'_>) -> bool,
) -> Result<bool, Error> {
    let bad = Error::Corrupted("directory entry");
    let mut at = 0usize;
    // Chaque entrée avance d'au moins 8 octets : la boucle finit.
    while let Some(head) = at.checked_add(8).and_then(|end| region.get(at..end)) {
        let ino = le32(head, 0)?;
        let record = usize::from(le16(head, 4)?);
        let name_len = usize::from(head.get(6).copied().unwrap_or(0));
        let end = at.checked_add(record).ok_or(bad)?;
        // Un enregistrement loge au moins son en-tête de 8 octets : la
        // dernière condition le dit aussi quand le nom est vide.
        if record % 4 != 0 || end > region.len() || name_len.saturating_add(8) > record {
            return Err(bad);
        }
        let name_at = at.saturating_add(8);
        let name = region
            .get(name_at..name_at.saturating_add(name_len))
            .ok_or(bad)?;
        if ino != 0 && !name.is_empty() && name != b"." && name != b".." {
            let kind = filetype.then(|| match head.get(7) {
                Some(1) => FileType::Regular,
                Some(2) => FileType::Directory,
                Some(7) => FileType::Symlink,
                _ => FileType::Other,
            });
            if !visit(DirEntry { ino, kind, name }) {
                return Ok(false);
            }
        }
        at = end;
    }
    Ok(true)
}

impl<D: BlockDevice> Ext4<D> {
    /// Présente à `visit` chaque entrée du dossier `dir`, dans l'ordre du
    /// disque, jusqu'à ce qu'elle rende `false`. Un dossier indexé
    /// (`htree`) est lu par ses feuilles, comme un dossier linéaire : ses
    /// blocs d'index, vides pour un lecteur linéaire, sont sautés.
    ///
    /// # Errors
    /// [`Error::NotADirectory`], [`Error::Corrupted`], [`Error::WorkLimit`]…
    pub fn for_each(
        &self,
        dir: &Inode,
        budget: &mut Budget,
        visit: &mut dyn FnMut(DirEntry<'_>) -> bool,
    ) -> Result<(), Error> {
        if dir.kind != FileType::Directory {
            return Err(Error::NotADirectory);
        }
        if dir.flags & FLAG_INLINE != 0 {
            // Les 4 premiers octets rangent l'inode du dossier parent.
            let end = usize::try_from(dir.size).unwrap_or(60).min(60);
            let first = dir.block.get(4..end).unwrap_or(&[]);
            if entries(first, self.filetype, visit)? {
                entries(&dir.extra, self.filetype, visit)?;
            }
            return Ok(());
        }
        let size = usize::try_from(self.block_size).map_err(|_| Error::Io)?;
        let (blocks, rest) = split(dir.size, self.block_size)?;
        if rest != 0 {
            return Err(Error::Corrupted("directory size"));
        }
        let mut block = vec![0u8; size];
        for index in 0..blocks {
            spend(budget, 1)?;
            let read = self.content(
                dir,
                index.saturating_mul(self.block_size),
                &mut block,
                budget,
            )?;
            if read != size {
                return Err(Error::Corrupted("directory size"));
            }
            let mut region = block.as_slice();
            if self.seed.is_some() {
                let cut = size.saturating_sub(12);
                let tail = block.get(cut..).unwrap_or(&[]);
                // Fausse entrée de fin : inode 0, 12 octets, genre 0xDE.
                if tail.get(..8) == Some(&[0, 0, 0, 0, 12, 0, 0, 0xDE]) {
                    region = block.get(..cut).unwrap_or(&[]);
                    if chain(dir.seed, &[region]) != le32(tail, 8)? {
                        return Err(Error::Corrupted("directory block checksum"));
                    }
                } else if dir.flags & FLAG_INDEX == 0 {
                    return Err(Error::Corrupted("directory block without checksum"));
                }
            }
            if !entries(region, self.filetype, visit)? {
                break;
            }
        }
        Ok(())
    }

    /// L'inode que `name` désigne dans le dossier `dir`.
    ///
    /// # Errors
    /// [`Error::NotFound`], [`Error::NotADirectory`]…
    pub fn lookup(&self, dir: &Inode, name: &[u8], budget: &mut Budget) -> Result<u32, Error> {
        let mut found = None;
        self.for_each(dir, budget, &mut |entry| {
            if entry.name == name {
                found = Some(entry.ino);
            }
            found.is_none()
        })?;
        found.ok_or(Error::NotFound)
    }

    /// L'entrée de `dir` dont le nom suit `after` dans l'ordre des octets,
    /// parmi celles que `keep` retient : son inode et son nom. Un dossier
    /// ext4 n'est pas trié : tout le dossier est parcouru.
    ///
    /// # Errors
    /// [`Error::NotADirectory`], [`Error::WorkLimit`]…
    pub fn next_after(
        &self,
        dir: &Inode,
        after: &[u8],
        keep: &dyn Fn(&[u8]) -> bool,
        budget: &mut Budget,
    ) -> Result<Option<(u32, Vec<u8>)>, Error> {
        let mut best: Option<(u32, Vec<u8>)> = None;
        self.for_each(dir, budget, &mut |entry| {
            let closer = best
                .as_ref()
                .is_none_or(|(_, name)| entry.name < name.as_slice());
            if entry.name > after && closer && keep(entry.name) {
                best = Some((entry.ino, entry.name.to_vec()));
            }
            true
        })?;
        Ok(best)
    }
}
