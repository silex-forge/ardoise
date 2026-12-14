//! Périphérique de blocs abstrait, et un périphérique en mémoire.

use alloc::vec;
use alloc::vec::Vec;

use ardoise_format::{BLOCK_SIZE, BLOCK_SIZE_U64, Block};

/// Échec d'entrée-sortie du périphérique.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoError;

/// Périphérique de blocs de 4 096 octets, lu par `&self` : un lecteur peut
/// être partagé entre fils si le périphérique est `Sync`.
pub trait BlockDevice {
    /// Nombre de blocs.
    fn block_count(&self) -> u64;
    /// Lit le bloc `index` dans `buf`.
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError>;
}

/// Périphérique inscriptible.
pub trait BlockDeviceMut: BlockDevice {
    /// Écrit le bloc `index`.
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError>;
    /// Rend durables les écritures précédentes.
    fn flush(&mut self) -> Result<(), IoError>;
    /// Le périphérique sait-il rendre ses écritures durables (`flush`
    /// honoré) ? Un disque qui répond non (`NotDurable`) n'est monté en
    /// écriture que sur option explicite (`allow_volatile`).
    fn durable(&self) -> bool {
        true
    }
}

impl<D: BlockDevice + ?Sized> BlockDevice for &D {
    fn block_count(&self) -> u64 {
        (**self).block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        (**self).read_block(index, buf)
    }
}

/// Lit `buf.len()` octets à l'octet `offset` du périphérique, à cheval sur
/// autant de blocs qu'il faut (structures qui ne sont pas alignées sur
/// 4 096 octets : table de partitions, autres systèmes de fichiers).
///
/// # Errors
/// [`IoError`] : lecture refusée, ou plage hors du périphérique.
pub fn read_bytes<D: BlockDevice + ?Sized>(
    dev: &D,
    offset: u64,
    buf: &mut [u8],
) -> Result<(), IoError> {
    let mut block = [0u8; BLOCK_SIZE];
    let mut at = offset;
    let mut done = 0usize;
    while done < buf.len() {
        dev.read_block(at / BLOCK_SIZE_U64, &mut block)?;
        let skip = usize::try_from(at % BLOCK_SIZE_U64).map_err(|_| IoError)?;
        let part = block.get(skip..).ok_or(IoError)?;
        let rest = buf.get_mut(done..).ok_or(IoError)?;
        let len = part.len().min(rest.len());
        rest.get_mut(..len)
            .ok_or(IoError)?
            .copy_from_slice(part.get(..len).ok_or(IoError)?);
        done = done.checked_add(len).ok_or(IoError)?;
        at = at.checked_add(len as u64).ok_or(IoError)?;
    }
    Ok(())
}

/// Volume en mémoire, bloc par bloc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemDevice {
    blocks: Vec<Block>,
}

impl MemDevice {
    /// Volume de `blocks` blocs nuls.
    #[must_use]
    pub fn new(blocks: u64) -> Self {
        let n = usize::try_from(blocks).unwrap_or(0);
        Self {
            blocks: vec![[0u8; BLOCK_SIZE]; n],
        }
    }

    /// Volume à partir d'octets (complétés de zéros jusqu'au bloc entier).
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let blocks = bytes
            .chunks(BLOCK_SIZE)
            .map(|c| {
                let mut b = [0u8; BLOCK_SIZE];
                if let Some(dst) = b.get_mut(..c.len()) {
                    dst.copy_from_slice(c);
                }
                b
            })
            .collect();
        Self { blocks }
    }

    /// Octets du volume.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.blocks.iter().flatten().copied().collect()
    }

    /// Accès direct à un bloc (tests, fuzzing).
    pub fn block_mut(&mut self, index: u64) -> Option<&mut Block> {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.blocks.get_mut(i))
    }

    /// Accès direct à un bloc, en lecture.
    #[must_use]
    pub fn block(&self, index: u64) -> Option<&Block> {
        usize::try_from(index).ok().and_then(|i| self.blocks.get(i))
    }
}

impl BlockDevice for MemDevice {
    fn block_count(&self) -> u64 {
        self.blocks.len() as u64
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        *buf = *self.block(index).ok_or(IoError)?;
        Ok(())
    }
}

impl BlockDeviceMut for MemDevice {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        *self.block_mut(index).ok_or(IoError)? = *data;
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}
