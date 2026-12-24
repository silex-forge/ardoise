//! Superbloc (conception 5.4).

use crate::codec::{Reader, Writer};
use crate::crc32c::crc32c;
use crate::radix::radix_capacity;
use crate::{
    BITMAP_BITS, BLOCK_SIZE, Block, BlockKind, FIRST_USER_OBJECT, FormatError, MAX_RADIX_HEIGHT,
    MAX_VOLUME_BLOCKS, MIN_VOLUME_BLOCKS, OBJECT_ID_LIMIT, POINTER_SIZE, Pointer, Volume,
};

/// Signature d'un superbloc.
pub const MAGIC: [u8; 8] = *b"ARDOISE\0";
/// Version du format.
pub const VERSION: u16 = 2;
/// Fonction incompatible 0 (0.19.0) : le volume porte la table des clés
/// (objet 4) et peut porter des domaines chiffrés. Un lecteur qui l'ignore
/// lirait du chiffré comme du clair, ou écrirait sans sceller : il ne
/// monte pas.
pub const INCOMPAT_ENCRYPTION: u32 = 1;
/// Fonction incompatible 1 (0.20.0) : des nœuds portent le drapeau
/// `DATED` (heures UTC, 0 = inconnue). Un lecteur d'avant refuserait ce
/// drapeau comme une corruption : il ne monte pas.
pub const INCOMPAT_DATES: u32 = 2;
/// Fonctions incompatibles connues de ce lecteur : un bit inconnu interdit
/// de monter le volume.
pub const KNOWN_INCOMPAT: u32 = INCOMPAT_ENCRYPTION | INCOMPAT_DATES;
/// Fonction « lecture seule compatible » 0 (0.18.0) : chaque domaine
/// autre que le système compte ses objets (fichiers et dossiers) dans son
/// enregistrement, octets 40..56. Un écrivain qui l'ignore ne les tiendrait
/// pas à jour : il ne doit pas écrire le volume.
pub const RO_COMPAT_OBJECT_COUNTS: u32 = 1;
/// Fonctions « lecture seule compatible » connues : un bit inconnu permet
/// de lire, interdit d'écrire.
pub const KNOWN_RO_COMPAT: u32 = RO_COMPAT_OBJECT_COUNTS;
/// Algorithme de somme 1 : CRC32C.
pub const CHECKSUM_CRC32C: u8 = 1;
/// Début de la somme du superbloc.
const SUM_OFFSET: usize = BLOCK_SIZE - 8;
/// Octet où commence la génération.
const GENERATION_OFFSET: usize = 40;

/// Superbloc décodé et validé.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Superblock {
    /// Copie miroir (blocs N − 2, N − 1) plutôt que primaire (0, 1).
    pub mirror: bool,
    /// Fonctions incompatibles (toutes connues : [`KNOWN_INCOMPAT`]).
    pub incompat: u32,
    /// Fonctions « lecture seule compatible » (bits inconnus permis : le
    /// volume se lit, ne s'écrit pas).
    pub ro_compat: u32,
    /// Fonctions compatibles (bits inconnus ignorés, conservés).
    pub compat: u32,
    /// Nombre de blocs du volume (au plus la taille de la partition).
    pub total_blocks: u64,
    /// Génération validée.
    pub generation: u64,
    /// UUID du volume.
    pub uuid: [u8; 16],
    /// Racine de la table des objets.
    pub object_table: Pointer,
    /// Racine de la carte d'espace.
    pub space_map: Pointer,
    /// Prochain identifiant d'objet.
    pub next_object: u64,
    /// Heure de la validation (ns UTC).
    pub commit_time: u64,
    /// Blocs réservés au système et aux validations.
    pub reserved_blocks: u64,
    /// Blocs alloués.
    pub used_blocks: u64,
}

impl Superblock {
    /// Case de la génération : 0 si paire, 1 si impaire.
    #[must_use]
    pub const fn slot(&self) -> u8 {
        (self.generation % 2) as u8
    }

    /// Le volume porte la table des clés et peut chiffrer des domaines.
    #[must_use]
    pub const fn encrypted(&self) -> bool {
        self.incompat & INCOMPAT_ENCRYPTION != 0
    }

    /// Des nœuds du volume peuvent être datés (drapeau `DATED`).
    #[must_use]
    pub const fn dated(&self) -> bool {
        self.incompat & INCOMPAT_DATES != 0
    }

    /// Le volume porte une fonction que ce lecteur ne sait pas écrire.
    #[must_use]
    pub const fn read_only_features(&self) -> bool {
        self.ro_compat & !KNOWN_RO_COMPAT != 0
    }

    /// Bloc où cette copie s'écrit.
    #[must_use]
    pub fn location(&self) -> u64 {
        position(self.total_blocks, self.slot(), self.mirror)
    }

    /// Géométrie du volume monté sur ce superbloc.
    #[must_use]
    pub const fn volume(&self) -> Volume {
        Volume {
            total_blocks: self.total_blocks,
            generation: self.generation,
        }
    }

    /// Règles propres au contenu (tout sauf la position et la somme).
    pub fn validate(&self) -> Result<(), FormatError> {
        if self.total_blocks < MIN_VOLUME_BLOCKS || self.total_blocks > MAX_VOLUME_BLOCKS {
            return Err(FormatError::BadVolumeSize);
        }
        if self.generation == 0 {
            return Err(FormatError::BadGeneration);
        }
        if self.incompat & !KNOWN_INCOMPAT != 0 {
            return Err(FormatError::UnknownFeatures);
        }
        if self.reserved_blocks > self.total_blocks / 2 {
            return Err(FormatError::BadReservedBlocks);
        }
        if self.used_blocks > self.total_blocks {
            return Err(FormatError::BadUsedBlocks);
        }
        let vol = self.volume();
        let ot = &self.object_table;
        if ot.level >= MAX_RADIX_HEIGHT {
            return Err(FormatError::BadLevel);
        }
        ot.check(&vol, BlockKind::ObjectTable, ot.level)?;
        if self.next_object < FIRST_USER_OBJECT
            || self.next_object > OBJECT_ID_LIMIT
            || self.next_object > radix_capacity(ot.level.saturating_add(1))
        {
            return Err(FormatError::BadNextObject);
        }
        let sm = &self.space_map;
        if sm.level >= MAX_RADIX_HEIGHT
            || radix_capacity(sm.level.saturating_add(1)).saturating_mul(BITMAP_BITS)
                < self.total_blocks
        {
            return Err(FormatError::BadLevel);
        }
        sm.check(&vol, BlockKind::SpaceMap, sm.level)
    }

    /// Encode le superbloc, somme comprise.
    pub fn encode(&self) -> Result<Block, FormatError> {
        self.validate()?;
        let mut b = [0u8; BLOCK_SIZE];
        let mut w = Writer::new(&mut b);
        w.put(&MAGIC)?;
        w.u16(VERSION)?;
        w.u8(CHECKSUM_CRC32C)?;
        w.u8(self.slot())?;
        w.u8(u8::from(self.mirror))?;
        w.u8(1)?;
        w.u16(0)?;
        w.u32(4096)?;
        w.u32(self.incompat)?;
        w.u32(self.ro_compat)?;
        w.u32(self.compat)?;
        w.u64(self.total_blocks)?;
        w.u64(self.generation)?;
        w.put(&self.uuid)?;
        w.put(&Pointer::encode(Some(&self.object_table)))?;
        w.put(&Pointer::encode(Some(&self.space_map)))?;
        w.u64(self.next_object)?;
        w.u64(self.commit_time)?;
        w.u64(self.reserved_blocks)?;
        w.u64(self.used_blocks)?;
        let sum = crc32c(b.get(..SUM_OFFSET).unwrap_or(&[]));
        if let Some(tail) = b.get_mut(SUM_OFFSET..) {
            tail.copy_from_slice(&u64::from(sum).to_le_bytes());
        }
        Ok(b)
    }

    /// Décode la copie lue au bloc `position` d'une partition de
    /// `partition_blocks` blocs : somme, puis chaque règle, dans l'ordre de
    /// la conception (5.4). Une version autre que 2 ou une fonction
    /// incompatible inconnue rendent [`FormatError::BadVersion`] et
    /// [`FormatError::UnknownFeatures`] : le montage refuse alors le volume
    /// entier au lieu de se replier sur une génération plus ancienne.
    pub fn decode(
        block: &Block,
        position: u64,
        partition_blocks: u64,
    ) -> Result<Self, FormatError> {
        let (body, sum) = block.split_at(SUM_OFFSET);
        let mut rs = Reader::new(sum);
        if rs.checksum().ok() != Some(crc32c(body)) {
            return Err(FormatError::BadSuperblockChecksum);
        }
        let mut r = Reader::new(body);
        if r.array::<8>()? != MAGIC {
            return Err(FormatError::BadMagic);
        }
        if r.u16()? != VERSION {
            return Err(FormatError::BadVersion);
        }
        if r.u8()? != CHECKSUM_CRC32C {
            return Err(FormatError::BadChecksumAlgorithm);
        }
        let slot = r.u8()?;
        let copy = r.u8()?;
        if r.u8()? != 1 {
            return Err(FormatError::BadMetadataCopies);
        }
        r.zeros(2)?;
        if r.u32()? != 4096 {
            return Err(FormatError::BadBlockSize);
        }
        let incompat = r.u32()?;
        if incompat & !KNOWN_INCOMPAT != 0 {
            return Err(FormatError::UnknownFeatures);
        }
        let ro_compat = r.u32()?;
        let compat = r.u32()?;
        let total_blocks = r.u64()?;
        let generation = r.u64()?;
        let uuid = r.array::<16>()?;
        let object_table = r.array::<POINTER_SIZE>()?;
        let space_map = r.array::<POINTER_SIZE>()?;
        let next_object = r.u64()?;
        let commit_time = r.u64()?;
        let reserved_blocks = r.u64()?;
        let used_blocks = r.u64()?;
        r.zero_tail()?;
        if total_blocks > partition_blocks {
            return Err(FormatError::BadVolumeSize);
        }
        if generation == 0 {
            return Err(FormatError::BadGeneration);
        }
        let (want_slot, want_mirror) =
            expected_position(total_blocks, position).ok_or(FormatError::BadSlot)?;
        if slot > 1 || u64::from(slot) != generation % 2 || slot != want_slot {
            return Err(FormatError::BadSlot);
        }
        if copy > 1 || (copy == 1) != want_mirror {
            return Err(FormatError::BadCopy);
        }
        let s = Self {
            mirror: want_mirror,
            incompat,
            ro_compat,
            compat,
            total_blocks,
            generation,
            uuid,
            object_table: Pointer::decode(&object_table)?.ok_or(FormatError::MissingPointer)?,
            space_map: Pointer::decode(&space_map)?.ok_or(FormatError::MissingPointer)?,
            next_object,
            commit_time,
            reserved_blocks,
            used_blocks,
        };
        s.validate()?;
        Ok(s)
    }
}

/// Bloc d'une copie : case 0 ou 1, primaire ou miroir.
#[must_use]
pub fn position(total_blocks: u64, slot: u8, mirror: bool) -> u64 {
    let base = if mirror {
        total_blocks.saturating_sub(2)
    } else {
        0
    };
    base.saturating_add(u64::from(slot & 1))
}

/// Les quatre positions des superblocs, dans l'ordre (0, 1, N − 2, N − 1).
#[must_use]
pub fn positions(total_blocks: u64) -> [u64; 4] {
    [
        0,
        1,
        total_blocks.saturating_sub(2),
        total_blocks.saturating_sub(1),
    ]
}

/// Marque d'un effacement en cours (0.22.0), en tête du bloc 0 : le
/// volume qui était là est en train d'être effacé pour être reformaté
/// (activation du chiffrement). Tant qu'elle y est, la partition n'est
/// plus un volume, quoi que portent ses autres blocs : coupée là, elle est
/// reformatée au démarrage suivant. Ce n'est pas la marque d'un superbloc
/// ([`MAGIC`]) : une version d'avant n'y voit rien d'Ardoise.
pub const ERASING: [u8; 8] = *b"ARDOISE\x01";

/// Le bloc 0 d'une partition en cours d'effacement : [`ERASING`], puis des
/// zéros.
#[must_use]
pub fn erasing_block() -> Block {
    let mut block = [0; crate::BLOCK_SIZE];
    if let Some(head) = block.get_mut(..ERASING.len()) {
        head.copy_from_slice(&ERASING);
    }
    block
}

/// `block`, lu au bloc 0, porte-t-il la marque d'un effacement en cours ?
/// Seule sa tête compte : une écriture coupée entre deux secteurs laisse
/// la marque sur la fin de l'ancien bloc.
#[must_use]
pub fn is_erasing(block: &Block) -> bool {
    block.get(..ERASING.len()) == Some(ERASING.as_slice())
}

/// Ce qu'un bloc **dit** être, sans rien vérifier : s'il commence par la
/// marque d'Ardoise, la génération qu'il annonce. Ni somme ni règle : un
/// superbloc à demi écrit, ou abîmé, répond encore. Sert à reconnaître
/// qu'une partition a porté un volume Ardoise avant de la dire vierge.
#[must_use]
pub fn claimed_generation(block: &Block) -> Option<u64> {
    if block.get(..MAGIC.len()) != Some(MAGIC.as_slice()) {
        return None;
    }
    let bytes = block.get(GENERATION_OFFSET..GENERATION_OFFSET.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// Case et copie attendues à une position ; `None` si ce n'en est pas une.
fn expected_position(total_blocks: u64, position: u64) -> Option<(u8, bool)> {
    match position {
        0 => Some((0, false)),
        1 => Some((1, false)),
        p if p == total_blocks.saturating_sub(2) => Some((0, true)),
        p if p == total_blocks.saturating_sub(1) => Some((1, true)),
        _ => None,
    }
}
