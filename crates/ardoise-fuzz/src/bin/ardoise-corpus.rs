//! Corpus d'images mutées pour le lecteur indépendant (relecture n° 1,
//! I4) : `ardoise-corpus <dossier> <nombre> [graine]`.
//!
//! Chaque image `NNNN.img` est une image saine passée par le mutateur du
//! fuzzing (champs et greffes, sommes recalculées) ; `NNNN.txt` porte le
//! verdict d'Ardoise : première ligne `liste`, `refus`, `format` (non pris
//! en charge) ou `budget` (lecture plafonnée), suivie de `sain` ou
//! `fautif` selon `check`, puis la liste quand il y en a une.
//!
//! Une image sur quatre est chiffrée (0.19.0) : relue sans clé, ses
//! fichiers scellés se listent avec `chiffre` à la place de la somme.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ardoise_core::{CheckLimits, Error, Filesystem, check};
use ardoise_fuzz::chiffre::encrypted_image;
use ardoise_fuzz::layout::Layout;
use ardoise_fuzz::mutate::mutate;
use ardoise_fuzz::rng::{Rng, RngExt};
use ardoise_fuzz::targets::sample_image;
use ardoise_fuzz::vectors::try_listing;

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("dossier");
    let count: u64 = args.next().expect("nombre").parse().expect("nombre");
    let seed: u64 = args
        .next()
        .map_or(0xC0_4B05, |s| s.parse().expect("graine"));
    std::fs::create_dir_all(&dir).expect("dossier");
    for i in 0..count {
        let mut rng = Rng::new(seed.wrapping_add(i));
        let mut dev = if rng.one_in(4) {
            encrypted_image(&mut rng).0
        } else {
            sample_image(&mut rng, 30, false).1
        };
        let layout = Layout::of(&dev);
        let next = Filesystem::mount(&dev).map_or(16, |fs| fs.superblock().next_object);
        // Une image sur huit reste saine : l'accord doit être exact.
        if !rng.one_in(8) {
            mutate(&mut rng, &mut dev, &layout, next);
        }
        let verdict = match Filesystem::mount(&dev) {
            Err(Error::Unsupported) => "format\nfautif\n".to_string(),
            Err(_) => "refus\nfautif\n".to_string(),
            Ok(fs) => {
                let sound = check(&fs, &CheckLimits::default()).errors.is_empty();
                let sound = if sound { "sain" } else { "fautif" };
                match try_listing(&fs) {
                    Ok(list) => format!("liste\n{sound}\n{list}"),
                    Err(Error::WorkLimit) => format!("budget\n{sound}\n"),
                    Err(_) => format!("refus\n{sound}\n"),
                }
            }
        };
        std::fs::write(format!("{dir}/{i:04}.img"), dev.to_bytes()).expect("image");
        std::fs::write(format!("{dir}/{i:04}.txt"), verdict).expect("verdict");
    }
}
