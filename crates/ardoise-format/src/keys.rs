//! Table des clés (objet 4, 0.19.0) : huit emplacements de 128 octets, qui
//! enveloppent chacun la clé maîtresse du volume sous une clé tirée d'un
//! secret (phrase ou clé de secours). La clé maîtresse n'est jamais écrite
//! en clair ; les clés de domaine en sont dérivées, jamais écrites.
//!
//! Un emplacement :
//!
//! | Octets | Champ |
//! |---|---|
//! | 0 | genre : 0 vide, 1 phrase, 2 clé de secours |
//! | 1..4 | réservé, 0 |
//! | 4..8 | version de la clé maîtresse enveloppée |
//! | 8..20 | Argon2id : mémoire (Kio), passes, voies (phrase ; 0 sinon) |
//! | 20..24 | réservé, 0 |
//! | 24..40 | sel |
//! | 40..64 | nonce de l'enveloppe |
//! | 64..112 | clé maîtresse enveloppée (32) ‖ étiquette (16) |
//! | 112..128 | réservé, 0 |
//!
//! Un emplacement vide est nul. Les paramètres d'Argon2id ne sont pas
//! bornés ici : `fs` les passe à Onyx (`KdfParams::new`), qui les refuse
//! hors de ses bornes **avant** tout calcul.

use crate::codec::{Reader, Writer};
use crate::{FormatError, KEY_SLOT_SIZE, KEY_SLOTS, KEY_TABLE_SIZE, SEAL_NONCE_LEN, SEAL_TAG_LEN};

/// Longueur d'une clé maîtresse enveloppée, étiquette comprise.
pub const WRAPPED_KEY_LEN: usize = 32 + SEAL_TAG_LEN;
/// Longueur du sel d'un emplacement.
pub const SLOT_SALT_LEN: usize = 16;

/// Ce qui ouvre un emplacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    /// Une phrase, par Argon2id à ces paramètres.
    Passphrase {
        /// Mémoire, en Kio.
        m_kib: u32,
        /// Passes.
        t: u32,
        /// Voies.
        p: u32,
    },
    /// La clé de secours : 256 bits aléatoires, montrés une fois.
    Recovery,
}

/// Un emplacement occupé.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeySlot {
    /// Ce qui l'ouvre.
    pub kind: SlotKind,
    /// Version de la clé maîtresse enveloppée.
    pub version: u32,
    /// Sel, aléatoire.
    pub salt: [u8; SLOT_SALT_LEN],
    /// Nonce de l'enveloppe, aléatoire.
    pub nonce: [u8; SEAL_NONCE_LEN],
    /// Clé maîtresse enveloppée ‖ étiquette.
    pub wrapped: [u8; WRAPPED_KEY_LEN],
}

/// La table : [`KEY_SLOTS`] emplacements, vides ou occupés.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyTable {
    /// Les emplacements, dans l'ordre.
    pub slots: [Option<KeySlot>; KEY_SLOTS],
}

impl KeyTable {
    /// Version commune des emplacements occupés ; `None` si tous sont
    /// vides (volume chiffré pas encore activé).
    #[must_use]
    pub fn version(&self) -> Option<u32> {
        self.slots.iter().flatten().map(|s| s.version).next()
    }

    /// Règles de la table : une seule version de clé maîtresse.
    pub fn validate(&self) -> Result<(), FormatError> {
        let v = self.version();
        if self.slots.iter().flatten().any(|s| Some(s.version) != v) {
            return Err(FormatError::BadKeyTable);
        }
        Ok(())
    }

    /// Décode la table (contenu de l'objet 4, exactement
    /// [`KEY_TABLE_SIZE`] octets).
    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        if bytes.len() != KEY_TABLE_SIZE {
            return Err(FormatError::BadKeyTable);
        }
        let mut t = Self::default();
        for (slot, chunk) in t.slots.iter_mut().zip(bytes.chunks_exact(KEY_SLOT_SIZE)) {
            *slot = decode_slot(chunk)?;
        }
        t.validate()?;
        Ok(t)
    }

    /// Encode la table après l'avoir validée.
    pub fn encode(&self) -> Result<[u8; KEY_TABLE_SIZE], FormatError> {
        self.validate()?;
        let mut b = [0u8; KEY_TABLE_SIZE];
        for (slot, chunk) in self.slots.iter().zip(b.chunks_exact_mut(KEY_SLOT_SIZE)) {
            if let Some(s) = slot {
                encode_slot(s, chunk)?;
            }
        }
        Ok(b)
    }
}

fn decode_slot(chunk: &[u8]) -> Result<Option<KeySlot>, FormatError> {
    let mut r = Reader::new(chunk);
    let kind = r.u8()?;
    if kind == 0 {
        r.zeros(KEY_SLOT_SIZE - 1)
            .map_err(|_| FormatError::BadKeyTable)?;
        return Ok(None);
    }
    let bad = |_| FormatError::BadKeyTable;
    r.zeros(3).map_err(bad)?;
    let version = r.u32()?;
    let (m_kib, t, p) = (r.u32()?, r.u32()?, r.u32()?);
    r.zeros(4).map_err(bad)?;
    let salt = r.array()?;
    let nonce = r.array()?;
    let wrapped = r.array()?;
    r.zeros(16).map_err(bad)?;
    let kind = match kind {
        1 if m_kib != 0 && t != 0 && p != 0 => SlotKind::Passphrase { m_kib, t, p },
        2 if (m_kib, t, p) == (0, 0, 0) => SlotKind::Recovery,
        _ => return Err(FormatError::BadKeyTable),
    };
    Ok(Some(KeySlot {
        kind,
        version,
        salt,
        nonce,
        wrapped,
    }))
}

fn encode_slot(s: &KeySlot, chunk: &mut [u8]) -> Result<(), FormatError> {
    let (kind, m_kib, t, p) = match s.kind {
        SlotKind::Passphrase { m_kib, t, p } => {
            if m_kib == 0 || t == 0 || p == 0 {
                return Err(FormatError::BadKeyTable);
            }
            (1, m_kib, t, p)
        }
        SlotKind::Recovery => (2, 0, 0, 0),
    };
    let mut w = Writer::new(chunk);
    w.u8(kind)?;
    w.skip(3)?;
    w.u32(s.version)?;
    w.u32(m_kib)?;
    w.u32(t)?;
    w.u32(p)?;
    w.skip(4)?;
    w.put(&s.salt)?;
    w.put(&s.nonce)?;
    w.put(&s.wrapped)
}

impl KeySlot {
    /// Les octets que l'enveloppe authentifie avec la clé : tout
    /// l'emplacement sauf la clé enveloppée (genre, version, paramètres,
    /// sel, nonce), pour qu'un emplacement aux paramètres abaissés ou
    /// déplacé ne s'ouvre pas (l'indice et le volume s'y ajoutent dans
    /// `fs`).
    #[must_use]
    pub fn bound_bytes(&self) -> [u8; 64] {
        let mut b = [0u8; KEY_SLOT_SIZE];
        // Un emplacement occupé et valide s'encode toujours ; un genre
        // Passphrase à paramètres nuls donne des octets nuls ici, et la
        // table qui le porte est refusée par `encode`.
        let _ = encode_slot(self, &mut b);
        let mut out = [0u8; 64];
        out.copy_from_slice(b.get(..64).unwrap_or(&[0; 64]));
        out
    }
}
