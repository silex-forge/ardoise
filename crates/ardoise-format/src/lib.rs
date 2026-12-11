//! Format sur disque d'Ardoise, version 1.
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
pub use domain::{Domain, validate_domains};
pub use error::FormatError;
pub use extent::Extent;
pub use header::NodeHeader;
pub use kinds::{BlockKind, DomainKind, ObjectKind};
pub use limits::*;
pub use name::validate_name;
pub use node::{NodeContent, ObjectNode, blocks_for, check_extent_order};
pub use pointer::Pointer;
pub use radix::{
    bitmap_count, bitmap_get, bitmap_set, bitmap_set_range, encode_radix, radix_capacity,
    radix_digit, radix_entry, radix_height_for,
};
pub use superblock::{CHECKSUM_CRC32C, MAGIC, Superblock, VERSION, position, positions};
pub use volume::Volume;
