//! Vecteurs figés : la construction refait à l'octet l'image versée au
//! dépôt, et la lecture en tire la liste versée. Un changement du format,
//! de la construction ou de la lecture se voit ici ; régénérer par
//! `cargo run -p ardoise-fuzz --bin ardoise-vecteurs` est un acte
//! délibéré, signalé au CHANGELOG.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ardoise_core::{Filesystem, check};
use ardoise_fuzz::vectors::{REFERENCE_BLOCKS, listing, reference_image};

const IMAGE: &[u8] = include_bytes!("../../../tests/vecteurs/reference.img");
const LISTING: &str = include_str!("../../../tests/vecteurs/reference.txt");

#[test]
fn build_reproduces_the_reference_image_byte_for_byte() {
    let dev = reference_image();
    let bytes = dev.to_bytes();
    assert_eq!(bytes.len() as u64, REFERENCE_BLOCKS * 4096);
    if bytes != IMAGE {
        let first = bytes.iter().zip(IMAGE).position(|(a, b)| a != b);
        panic!("l'image diffère de la référence (premier octet : {first:?})");
    }
}

#[test]
fn the_reference_image_reads_to_the_reference_listing() {
    let dev = ardoise_core::MemDevice::from_bytes(IMAGE);
    let fs = Filesystem::mount(&dev).expect("montage");
    assert_eq!(listing(&fs), LISTING);
    let report = check(&fs, &ardoise_core::CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

/// L'image de référence de 0.19.0, d'avant les dates : figée telle
/// qu'elle était, elle se lit encore à la même liste, saine.
const LEGACY: &[u8] = include_bytes!("../../../tests/vecteurs/reference-0.19.img");

#[test]
fn the_image_from_before_the_dates_still_reads_to_the_reference_listing() {
    let dev = ardoise_core::MemDevice::from_bytes(LEGACY);
    let fs = Filesystem::mount(dev).expect("montage");
    assert_eq!(fs.superblock().incompat, 0);
    assert_eq!(listing(&fs), LISTING);
    let report = check(&fs, &ardoise_core::CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}
