//! Contenu d'un inode : arbre d'étendues, données en ligne, lien.

use alloc::vec;
use alloc::vec::Vec;

use ardoise_core::{BlockDevice, Budget};

use crate::{
    Error, Ext4, FLAG_ENCRYPT, FLAG_EXTENTS, FLAG_INLINE, FileType, Inode, Unsupported, chain,
    le16, le32, spend, split, wide,
};

/// Signature d'un nœud d'étendues.
const EXTENT_MAGIC: u16 = 0xF30A;
/// Profondeur d'un arbre d'étendues, au plus (celle du noyau).
const MAX_DEPTH: u16 = 5;
/// Signature de la zone d'attributs rangée dans l'inode.
const XATTR_MAGIC: u32 = 0xEA02_0000;
/// Attributs examinés dans un inode, au plus.
const MAX_XATTRS: usize = 64;

/// Une étendue : `len` blocs logiques depuis `first`, rangés depuis `start`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Extent {
    first: u64,
    len: u64,
    start: u64,
    /// Allouée mais jamais écrite : se lit comme des zéros.
    unwritten: bool,
}

/// La suite des données en ligne : la valeur de l'attribut `system.data`
/// de la zone `area` (ce qui suit le corps fixe de l'inode). Absente ou
/// vide : rien.
pub(crate) fn inline_extra(area: &[u8]) -> Result<Vec<u8>, Error> {
    if area.get(..4) != Some(XATTR_MAGIC.to_le_bytes().as_slice()) {
        return Ok(Vec::new());
    }
    let entries = area.get(4..).unwrap_or(&[]);
    let mut at = 0usize;
    for _ in 0..MAX_XATTRS {
        let Some(head) = at.checked_add(16).and_then(|end| entries.get(at..end)) else {
            break;
        };
        if head.iter().take(4).all(|&b| b == 0) {
            break;
        }
        let name_len = usize::from(head.first().copied().unwrap_or(0));
        let index = head.get(1).copied().unwrap_or(0);
        let (offset, size) = (usize::from(le16(head, 2)?), le32(head, 8)?);
        let name_at = at.saturating_add(16);
        let name = name_at
            .checked_add(name_len)
            .and_then(|end| entries.get(name_at..end))
            .ok_or(Error::Corrupted("inline attribute name"))?;
        if index == 7 && name == b"data" {
            let size = usize::try_from(size).map_err(|_| Error::Corrupted("inline data"))?;
            return offset
                .checked_add(size)
                .and_then(|end| entries.get(offset..end))
                .map(<[u8]>::to_vec)
                .ok_or(Error::Corrupted("inline data"));
        }
        // Entrée suivante : en-tête et nom, arrondis à 4 octets.
        at = name_at.saturating_add(name_len).saturating_add(3) & !3;
    }
    Ok(Vec::new())
}

impl<D: BlockDevice> Ext4<D> {
    /// En-tête d'un nœud d'étendues : nombre d'entrées, capacité,
    /// profondeur.
    fn extent_header(node: &[u8]) -> Result<(usize, usize, u16), Error> {
        let bad = Error::Corrupted("extent node");
        if le16(node, 0)? != EXTENT_MAGIC {
            return Err(bad);
        }
        let (entries, max) = (usize::from(le16(node, 2)?), usize::from(le16(node, 4)?));
        let room = node.len().saturating_sub(12) / 12;
        if entries > max || max > room {
            return Err(bad);
        }
        Ok((entries, max, le16(node, 6)?))
    }

    /// L'étendue qui couvre le bloc logique `block` de `inode` ; `None`
    /// pour un trou.
    pub(crate) fn extent(
        &self,
        inode: &Inode,
        block: u64,
        budget: &mut Budget,
    ) -> Result<Option<Extent>, Error> {
        let mut node = inode.block.to_vec();
        let (_, _, mut depth) = Self::extent_header(&node)?;
        if depth > MAX_DEPTH {
            return Err(Error::Corrupted("extent tree depth"));
        }
        loop {
            let (entries, _, found) = Self::extent_header(&node)?;
            if found != depth {
                return Err(Error::Corrupted("extent tree depth"));
            }
            // La dernière entrée qui commence à `block` ou avant.
            let mut chosen = None;
            for index in 0..entries {
                let at = index.saturating_mul(12).saturating_add(12);
                if u64::from(le32(&node, at)?) > block {
                    break;
                }
                chosen = Some(at);
            }
            let Some(at) = chosen else {
                return Ok(None);
            };
            if depth == 0 {
                let raw_len = le16(&node, at.saturating_add(4))?;
                let unwritten = raw_len > 32768;
                let len = u64::from(if unwritten {
                    raw_len.saturating_sub(32768)
                } else {
                    raw_len
                });
                let first = u64::from(le32(&node, at)?);
                let start = wide(
                    le32(&node, at.saturating_add(8))?,
                    u32::from(le16(&node, at.saturating_add(6))?),
                );
                if len == 0 || start.checked_add(len).is_none_or(|end| end > self.blocks) {
                    return Err(Error::Corrupted("extent out of the volume"));
                }
                let covers = block.saturating_sub(first) < len;
                return Ok(covers.then_some(Extent {
                    first,
                    len,
                    start,
                    unwritten,
                }));
            }
            let child = wide(
                le32(&node, at.saturating_add(4))?,
                u32::from(le16(&node, at.saturating_add(8))?),
            );
            spend(budget, 1)?;
            node = vec![0u8; usize::try_from(self.block_size).map_err(|_| Error::Io)?];
            self.read(child, 0, &mut node)?;
            let (_, max, _) = Self::extent_header(&node)?;
            if self.seed.is_some() {
                let end = max.saturating_mul(12).saturating_add(12);
                let covered = node.get(..end).ok_or(Error::Corrupted("extent node"))?;
                if chain(inode.seed, &[covered]) != le32(&node, end)? {
                    return Err(Error::Corrupted("extent block checksum"));
                }
            }
            // Strictement décroissante : la descente finit.
            depth = depth.saturating_sub(1);
        }
    }

    /// Les données en ligne de `inode` : le début dans `i_block`, la suite
    /// dans l'attribut.
    pub(crate) fn inline(inode: &Inode) -> Vec<u8> {
        let mut bytes = inode.block.to_vec();
        bytes.extend_from_slice(&inode.extra);
        bytes.truncate(usize::try_from(inode.size).unwrap_or(usize::MAX));
        bytes
    }

    /// Lit le contenu de `inode` à `offset`, quel que soit son genre.
    pub(crate) fn content(
        &self,
        inode: &Inode,
        offset: u64,
        buf: &mut [u8],
        budget: &mut Budget,
    ) -> Result<usize, Error> {
        if inode.flags & FLAG_ENCRYPT != 0 {
            return Err(Error::Unsupported(Unsupported::Encrypted));
        }
        let left = usize::try_from(inode.size.saturating_sub(offset)).unwrap_or(usize::MAX);
        let len = buf.len().min(left);
        let buf = buf.get_mut(..len).ok_or(Error::Io)?;
        if inode.flags & FLAG_INLINE != 0 {
            let bytes = Self::inline(inode);
            let from = usize::try_from(offset).unwrap_or(usize::MAX);
            // Au-delà de ce qui est rangé : des zéros.
            buf.fill(0);
            if let Some(stored) = bytes.get(from..) {
                let n = stored.len().min(len);
                if let (Some(dst), Some(src)) = (buf.get_mut(..n), stored.get(..n)) {
                    dst.copy_from_slice(src);
                }
            }
            return Ok(len);
        }
        if inode.flags & FLAG_EXTENTS == 0 {
            return Err(Error::Unsupported(Unsupported::BlockMapped));
        }
        let mut done = 0usize;
        let mut current: Option<Extent> = None;
        while done < len {
            let at = offset.saturating_add(done as u64);
            let (block, skip) = split(at, self.block_size)?;
            let room = usize::try_from(self.block_size.saturating_sub(skip)).unwrap_or(0);
            let take = room.min(len.saturating_sub(done));
            let part = done
                .checked_add(take)
                .and_then(|end| buf.get_mut(done..end))
                .ok_or(Error::Io)?;
            let cached = current.is_some_and(|e| {
                block
                    .checked_sub(e.first)
                    .is_some_and(|ahead| ahead < e.len)
            });
            if !cached {
                current = self.extent(inode, block, budget)?;
            }
            match current {
                Some(extent) if !extent.unwritten => {
                    spend(budget, 1)?;
                    let physical = extent
                        .start
                        .saturating_add(block.saturating_sub(extent.first));
                    self.read(physical, skip, part)?;
                }
                // Trou, ou étendue jamais écrite : des zéros.
                _ => part.fill(0),
            }
            done = done.saturating_add(take);
        }
        Ok(len)
    }

    /// Lit jusqu'à `buf.len()` octets du fichier ordinaire `inode` à
    /// `offset` ; moins à la fin du fichier seulement. Un trou se lit
    /// comme des zéros.
    ///
    /// # Errors
    /// [`Error::NotAFile`], [`Error::Unsupported`], [`Error::Corrupted`]…
    pub fn read_at(
        &self,
        inode: &Inode,
        offset: u64,
        buf: &mut [u8],
        budget: &mut Budget,
    ) -> Result<usize, Error> {
        if inode.kind != FileType::Regular {
            return Err(Error::NotAFile);
        }
        self.content(inode, offset, buf, budget)
    }

    /// Écrit dans `buf` la cible du lien symbolique `inode` ; rend sa
    /// longueur. La cible est une donnée : ce lecteur ne la suit jamais.
    ///
    /// # Errors
    /// [`Error::NotALink`], [`Error::TooLarge`] si `buf` est trop petit…
    pub fn read_link(
        &self,
        inode: &Inode,
        buf: &mut [u8],
        budget: &mut Budget,
    ) -> Result<usize, Error> {
        if inode.kind != FileType::Symlink {
            return Err(Error::NotALink);
        }
        let len = usize::try_from(inode.size).map_err(|_| Error::TooLarge)?;
        let target = buf.get_mut(..len).ok_or(Error::TooLarge)?;
        // Lien court : la cible tient dans l'inode, sans étendue.
        if inode.flags & (FLAG_EXTENTS | FLAG_INLINE) == 0 && len < 60 {
            target.copy_from_slice(inode.block.get(..len).ok_or(Error::TooLarge)?);
            return Ok(len);
        }
        self.content(inode, 0, target, budget)
    }
}
