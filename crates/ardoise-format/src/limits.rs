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
/// Table des clés (0.19.0) : présente si et seulement si le volume porte
/// [`crate::INCOMPAT_ENCRYPTION`].
pub const OBJ_KEYS: u64 = 4;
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
/// Nonce d'une étendue ou de données en ligne scellées (XChaCha20).
pub const SEAL_NONCE_LEN: usize = 24;
/// Étiquette d'authentification (Poly1305).
pub const SEAL_TAG_LEN: usize = 16;
/// Nonce et étiquette rangés avec un contenu scellé.
pub const SEAL_LEN: usize = SEAL_NONCE_LEN + SEAL_TAG_LEN;
/// Nonce d'un objet chiffré (entrée de la dérivation de sa clé).
pub const OBJECT_NONCE_LEN: usize = 16;
/// Taille d'une étendue scellée : 32 octets, nonce, étiquette.
pub const SEALED_EXTENT_SIZE: usize = EXTENT_SIZE + SEAL_LEN;
/// Plus grandes données en ligne d'un objet chiffré (nonce et étiquette en
/// fin de charge).
pub const MAX_INLINE_SEALED: usize = MAX_INLINE - SEAL_LEN;
/// Plus d'étendues scellées rangées dans le nœud.
pub const MAX_NODE_EXTENTS_SEALED: usize = NODE_PAYLOAD_LEN / SEALED_EXTENT_SIZE;
/// Étendues scellées d'une feuille d'arbre d'étendues.
pub const EXTENT_LEAF_MAX_SEALED: usize = EXTENT_LEAF_MAX * EXTENT_SIZE / SEALED_EXTENT_SIZE;
/// Emplacements de la table des clés.
pub const KEY_SLOTS: usize = 8;
/// Taille d'un emplacement de clé.
pub const KEY_SLOT_SIZE: usize = 128;
/// Taille de la table des clés.
pub const KEY_TABLE_SIZE: usize = KEY_SLOTS * KEY_SLOT_SIZE;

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

/// Hachage à clé d'un nom chiffré (0.21.0), en tête du nom stocké : la clé
/// de l'arbre du dossier commence par lui.
pub const NAME_HASH_LEN: usize = 16;
/// Pas de remplissage d'un nom chiffré : sa longueur ne se lit qu'à 32
/// octets près.
pub const NAME_PAD: usize = 32;
/// Ce qu'un nom chiffré ajoute au nom rempli : hachage, nonce, étiquette.
pub const SEALED_NAME_OVERHEAD: usize = NAME_HASH_LEN + SEAL_LEN;
/// Plus long nom stocké chiffré : 255 octets remplis à 256.
pub const MAX_SEALED_NAME_LEN: usize = SEALED_NAME_OVERHEAD + 256;
