//! Cœur d'Ardoise : montage, lecture vérifiée, vérification complète,
//! construction d'image, et écriture par copie sur écriture ([`FsWriter`] :
//! opérations en mémoire, validation atomique d'une génération, domaines et
//! quotas, lots, vérification de surface), derrière un trait de
//! périphérique de blocs. Sans entrée-sortie propre, `no_std` + `alloc`,
//! sans `unsafe`.
//!
//! **Toute image est une entrée hostile** : chaque opération porte un
//! [`Budget`] de blocs lus, chaque descente suit des niveaux strictement
//! décroissants, chaque bloc est vérifié contre son pointeur avant usage.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod budget;
mod build;
mod check;
mod cles;
mod commit;
mod crypt;
mod device;
mod error;
mod floor;
mod fs;
mod noms;
mod scrub;
mod tree;
mod write;

pub use budget::Budget;
pub use build::{
    BUILD_GENERATION, BuildError, BuildOptions, BuildReport, ContentSource, Dir, Entry, build,
    build_with, default_reserve,
};
pub use check::{CheckLimits, CheckReport, check, memory_bound};
pub use cles::KeyState;
pub use crypt::{BOUND_KEY_VERSION, PASSPHRASE_PARAMS, RECOVERY_KEY_LEN, Secret};
pub use device::{BlockDevice, BlockDeviceMut, IoError, MemDevice, read_bytes};
pub use error::Error;
pub use fs::{CopyState, Filesystem, MAX_LIST, MAX_PATH_LEN, MountReport, Stat};
/// La source d'aléa qu'attend [`FsWriter::set_entropy`] (Onyx).
pub use onyx_crypto::{EntropySource, RandomError};
pub use scrub::{SCRUB_STEP_BLOCKS, ScrubCursor, ScrubStep};
pub use write::cles::{Activation, Old};
pub use write::{FsWriter, MAX_BATCH_DIRS, MAX_BATCH_OPS, Op, SyncReport, WriteOptions};
