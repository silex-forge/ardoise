//! Cœur d'Ardoise : montage, lecture vérifiée, vérification complète et
//! construction d'image, derrière un trait de périphérique de blocs. Sans
//! entrée-sortie propre, `no_std` + `alloc`, sans `unsafe`.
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
mod device;
mod error;
mod fs;

pub use budget::Budget;
pub use build::{
    BUILD_GENERATION, BuildError, BuildOptions, BuildReport, ContentSource, Dir, Entry, build,
    build_with, default_reserve,
};
pub use check::{CheckLimits, CheckReport, check, memory_bound};
pub use device::{BlockDevice, BlockDeviceMut, IoError, MemDevice};
pub use error::Error;
pub use fs::{CopyState, Filesystem, MAX_LIST, MAX_PATH_LEN, MountReport, Stat};
