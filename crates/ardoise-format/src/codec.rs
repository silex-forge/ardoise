//! Lecture et écriture petit-boutistes bornées.

use crate::FormatError;

/// Curseur de lecture : toute lecture au-delà de la fin rend `Truncated`.
#[derive(Debug)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Curseur au début de `buf`.
    #[must_use]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Prend `n` octets.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], FormatError> {
        let end = self.pos.checked_add(n).ok_or(FormatError::Truncated)?;
        let s = self.buf.get(self.pos..end).ok_or(FormatError::Truncated)?;
        self.pos = end;
        Ok(s)
    }

    /// Prend `N` octets dans un tableau.
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], FormatError> {
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }

    /// Un octet.
    pub fn u8(&mut self) -> Result<u8, FormatError> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    /// Un `u16`.
    pub fn u16(&mut self) -> Result<u16, FormatError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    /// Un `u32`.
    pub fn u32(&mut self) -> Result<u32, FormatError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Un `u64`.
    pub fn u64(&mut self) -> Result<u64, FormatError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// `n` octets qui doivent être nuls.
    pub fn zeros(&mut self, n: usize) -> Result<(), FormatError> {
        if all_zero(self.take(n)?) {
            Ok(())
        } else {
            Err(FormatError::NonZeroReserved)
        }
    }

    /// Le reste du tampon doit être nul.
    pub fn zero_tail(&mut self) -> Result<(), FormatError> {
        let rest = self.buf.len().saturating_sub(self.pos);
        self.zeros(rest)
    }

    /// Une somme de 64 bits : CRC32C dans les 32 bits bas, 32 bits hauts nuls.
    pub fn checksum(&mut self) -> Result<u32, FormatError> {
        let lo = self.u32()?;
        if self.u32()? == 0 {
            Ok(lo)
        } else {
            Err(FormatError::BadChecksumHigh)
        }
    }
}

/// Curseur d'écriture : écrire au-delà de la fin rend `NodeOverflow`.
#[derive(Debug)]
pub struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> Writer<'a> {
    /// Curseur au début de `buf`.
    pub const fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Écrit des octets.
    pub fn put(&mut self, bytes: &[u8]) -> Result<(), FormatError> {
        let end = self
            .pos
            .checked_add(bytes.len())
            .ok_or(FormatError::NodeOverflow)?;
        self.buf
            .get_mut(self.pos..end)
            .ok_or(FormatError::NodeOverflow)?
            .copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }

    /// Avance de `n` octets (laissés tels quels, nuls dans un tampon neuf).
    pub fn skip(&mut self, n: usize) -> Result<(), FormatError> {
        let end = self.pos.checked_add(n).ok_or(FormatError::NodeOverflow)?;
        if end > self.buf.len() {
            return Err(FormatError::NodeOverflow);
        }
        self.pos = end;
        Ok(())
    }

    /// Un octet.
    pub fn u8(&mut self, v: u8) -> Result<(), FormatError> {
        self.put(&[v])
    }

    /// Un `u16`.
    pub fn u16(&mut self, v: u16) -> Result<(), FormatError> {
        self.put(&v.to_le_bytes())
    }

    /// Un `u32`.
    pub fn u32(&mut self, v: u32) -> Result<(), FormatError> {
        self.put(&v.to_le_bytes())
    }

    /// Un `u64`.
    pub fn u64(&mut self, v: u64) -> Result<(), FormatError> {
        self.put(&v.to_le_bytes())
    }

    /// Une somme de 64 bits (CRC32C, 32 bits hauts nuls).
    pub fn checksum(&mut self, v: u32) -> Result<(), FormatError> {
        self.u64(u64::from(v))
    }
}

/// Un bloc de zéros, pour comparer d'un seul tenant.
static ZEROS: [u8; 4096] = [0; 4096];

/// Tous les octets sont nuls. Comparés au bloc de zéros par tranches de
/// 4 Kio (une comparaison de mémoire) plutôt qu'octet par octet : même
/// réponse, et sous Miri, qui interprète chaque appel, des centaines de
/// fois moins de pas pour la queue réservée de chaque nœud lu (0.20.1).
pub(crate) fn all_zero(bytes: &[u8]) -> bool {
    bytes
        .chunks(ZEROS.len())
        .all(|chunk| ZEROS.get(..chunk.len()) == Some(chunk))
}
