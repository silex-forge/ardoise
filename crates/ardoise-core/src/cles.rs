//! Les clés d'un volume monté (0.19.0) : état du chiffrement, table des
//! clés, déverrouillage. Les opérations qui écrivent la table (activer,
//! changer de phrase, tourner la clé maîtresse) sont dans `write::cles`.

use ardoise_format::{FormatError, KeyTable, NodeContent, OBJ_KEYS, ObjectNode};

use crate::crypt::{Keyring, Place, Secret, unwrap};
use crate::fs::corrupt;
use crate::{BlockDevice, Budget, Error, Filesystem};

/// Où en est le chiffrement d'un volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyState {
    /// Le volume ne chiffre pas (format d'avant 0.19.0, ou formaté en
    /// clair).
    Clear,
    /// Activé, pas déverrouillé : les contenus chiffrés ne se lisent ni ne
    /// s'écrivent.
    Locked,
    /// Déverrouillé.
    Unlocked,
}

impl<D: BlockDevice> Filesystem<D> {
    /// Ce qui scelle le contenu de `node`, s'il est chiffré.
    pub(crate) fn place(&self, node: &ObjectNode) -> Option<Place> {
        node.object_nonce.map(|nonce| Place {
            domain: node.domain,
            object: node.id,
            nonce,
        })
    }

    /// Les clés ; [`Error::Locked`] avant le déverrouillage.
    pub(crate) fn keyring(&self) -> Result<&Keyring, Error> {
        self.keys.as_ref().ok_or(Error::Locked)
    }

    /// La table des clés validée ; `None` sur un volume qui ne chiffre
    /// pas.
    pub(crate) fn key_table(&self) -> Result<Option<KeyTable>, Error> {
        if !self.sb.encrypted() {
            return Ok(None);
        }
        let bad = corrupt(0, OBJ_KEYS);
        let node = self.node_any(OBJ_KEYS, &mut Budget::new(16))?;
        let NodeContent::Inline(data) = &node.content else {
            return Err(bad(FormatError::BadKeyTable));
        };
        KeyTable::decode(data).map(Some).map_err(bad)
    }

    /// État du chiffrement du volume.
    ///
    /// # Errors
    /// Table des clés illisible.
    pub fn key_state(&self) -> Result<KeyState, Error> {
        Ok(match self.key_table()? {
            None => KeyState::Clear,
            Some(_) if self.keys.is_some() => KeyState::Unlocked,
            Some(_) => KeyState::Locked,
        })
    }

    /// Déverrouille le volume : ouvre la clé maîtresse par le premier
    /// emplacement que `secret` ouvre, puis dérive la clé de chaque domaine
    /// chiffré. Rien n'est écrit.
    ///
    /// # Errors
    /// [`Error::NotEncrypted`] (volume en clair),
    /// [`Error::BadSecret`] (aucun emplacement ne s'ouvre), table des clés
    /// ou des domaines illisible, domaine d'une autre version de clé.
    pub fn unlock(&mut self, secret: Secret<'_>) -> Result<(), Error> {
        let table = self.key_table()?.ok_or(Error::NotEncrypted)?;
        let (version, vmk) = unwrap(&self.sb.uuid, &table, secret)?;
        let mut ring = Keyring::new(self.sb.uuid, version, vmk);
        self.add_domains(&mut ring)?;
        self.keys = Some(ring);
        Ok(())
    }

    /// Dérive dans `ring` la clé de chaque domaine chiffré du volume.
    pub(crate) fn add_domains(&self, ring: &mut Keyring) -> Result<(), Error> {
        for (i, d) in self.load_domains()?.iter().enumerate() {
            if !d.encrypted() {
                continue;
            }
            if d.key_version != ring.version() {
                return Err(corrupt(0, ardoise_format::OBJ_DOMAINS)(
                    FormatError::CipherMismatch,
                ));
            }
            ring.add_domain(u32::try_from(i).map_err(|_| Error::TooLarge)?, d)?;
        }
        Ok(())
    }

    /// Reverrouille le volume : les clés sont effacées.
    pub fn lock(&mut self) {
        self.keys = None;
    }
}
