//! Constantes et limites du format v2 (conception, sections 5.2 et 5.12).

/// Taille d'un bloc, en octets.
pub const BLOCK_SIZE: usize = 4096;
/// Taille d'un bloc, en octets, pour les calculs en `u64`.
pub const BLOCK_SIZE_U64: u64 = 4096;
/// Un bloc.
pub type Block = [u8; BLOCK_SIZE];

/// Plus petit volume accepté, en blocs.
pub const MIN_VOLUME_BLOCKS: u64 = 64;
/// Plus grand volume accepté, en blocs (2⁴⁰).
pub const MAX_VOLUME_BLOCKS: u64 = 1 << 40;

/// Table des domaines de quota.
pub const OBJ_DOMAINS: u64 = 1;
/// Dossier racine.
pub const OBJ_ROOT: u64 = 2;
/// Table des instantanés (nulle en v2).
pub const OBJ_SNAPSHOTS: u64 = 3;
/// Premier identifiant d'objet ordinaire.
pub const FIRST_USER_OBJECT: u64 = 16;
/// Identifiants d'objets : strictement inférieurs à 2⁴⁸ (jamais
/// réemployés : 890 ans à 10 000 créations par seconde soutenues).
pub const OBJECT_ID_LIMIT: u64 = 1 << 48;

/// Plus grand fichier, en blocs.
pub const MAX_FILE_BLOCKS: u64 = 1 << 32;
/// Plus longue étendue, en blocs.
pub const MAX_EXTENT_BLOCKS: u16 = 16;
/// Plus grandes données en ligne dans un nœud, en octets.
pub const MAX_INLINE: usize = 3072;
/// Plus d'étendues rangées dans le nœud.
pub const MAX_NODE_EXTENTS: usize = 96;

/// Pointeurs par bloc de radix (après l'en-tête de 32 octets).
pub const RADIX_FANOUT: u64 = 127;
/// Hauteur maximale d'un radix (127⁷ > 2⁴⁸).
pub const MAX_RADIX_HEIGHT: u8 = 7;
/// Profondeur maximale d'un arbre B+.
pub const MAX_TREE_DEPTH: u8 = 8;
/// Bits d'un bloc de la carte d'espace (octets 32 à 4 095).
pub const BITMAP_BITS: u64 = 32512;

/// Plus long nom, en octets.
pub const MAX_NAME_LEN: usize = 255;
/// Plus d'entrées dans un dossier.
pub const MAX_DIR_ENTRIES: u64 = 65536;
/// Domaines de quota d'un volume, au plus (table de 4 Mio).
pub const MAX_DOMAINS: u64 = 32768;

/// Taille d'un pointeur.
pub const POINTER_SIZE: usize = 32;
/// Taille d'un en-tête de nœud.
pub const HEADER_SIZE: usize = 32;
/// Taille d'une étendue.
pub const EXTENT_SIZE: usize = 32;
/// Taille d'un enregistrement de domaine.
pub const DOMAIN_SIZE: usize = 128;
/// Début de la charge d'un nœud d'objet.
pub const NODE_PAYLOAD_OFFSET: usize = 96;
/// Longueur de la charge d'un nœud d'objet.
pub const NODE_PAYLOAD_LEN: usize = 3072;
/// Étendues d'une feuille d'arbre d'étendues.
pub const EXTENT_LEAF_MAX: usize = 127;
/// Entrées d'un nœud interne d'arbre d'étendues.
pub const EXTENT_INNER_MAX: usize = 101;
/// Taille d'une entrée interne d'arbre d'étendues.
pub const EXTENT_INNER_SIZE: usize = 40;
