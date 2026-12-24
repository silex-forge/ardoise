//! Format sur disque d'Ardoise, version 2.
//!
//! Spécification à l'octet : `docs/design/conception.md`, section 5. Cette
//! crate ne fait aucune entrée-sortie : elle encode, décode et valide des
//! blocs. **Toute image est une entrée hostile** : chaque décodeur vérifie
//! chaque règle, ne panique jamais et n'alloue jamais en proportion d'une
//! valeur lue sans borne préalable.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod btree;
pub mod codec;
pub mod crc32c;
mod domain;
mod error;
mod extent;
mod header;
mod keys;
mod kinds;
mod limits;
mod name;
mod node;
mod pointer;
mod radix;
mod superblock;
mod volume;

pub use btree::{
    DirEntry, DirNode, ExtentNode, NODE_SPACE, dir_inner_entry_size, dir_leaf_entry_size,
};
pub use domain::{CIPHER_NONE, CIPHER_XCHACHA20_POLY1305, Domain, check_domain, validate_domains};
pub use error::FormatError;
pub use extent::{Extent, Seal, sealed_list};
pub use header::NodeHeader;
pub use keys::{KeySlot, KeyTable, SLOT_SALT_LEN, SlotKind, WRAPPED_KEY_LEN};
pub use kinds::{BlockKind, DomainKind, ObjectKind};
pub use limits::*;
pub use name::{
    sealed_name_len, validate_any_name, validate_name, validate_sealed_name, validate_stored_name,
};
pub use node::{
    Dates, NodeContent, ObjectNode, blocks_for, check_extent_order, max_inline, max_node_extents,
};
pub use pointer::Pointer;
pub use radix::{
    bitmap_count, bitmap_get, bitmap_set, bitmap_set_range, check_bitmap, check_radix,
    encode_radix, radix_capacity, radix_digit, radix_entry, radix_height_for, seal_bitmap,
};
pub use superblock::{
    CHECKSUM_CRC32C, ERASING, INCOMPAT_DATES, INCOMPAT_ENCRYPTION, KNOWN_INCOMPAT, KNOWN_RO_COMPAT,
    MAGIC, RO_COMPAT_OBJECT_COUNTS, Superblock, VERSION, claimed_generation, erasing_block,
    is_erasing, position, positions,
};
pub use volume::Volume;
