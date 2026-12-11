//! Écrit l'image de référence et sa liste : `ardoise-vecteurs <dossier>`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ardoise_core::Filesystem;
use ardoise_fuzz::vectors::{listing, reference_image};

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "tests/vecteurs".into());
    let dev = reference_image();
    std::fs::write(format!("{dir}/reference.img"), dev.to_bytes()).expect("image");
    let fs = Filesystem::mount(&dev).expect("montage");
    std::fs::write(format!("{dir}/reference.txt"), listing(&fs)).expect("liste");
}
