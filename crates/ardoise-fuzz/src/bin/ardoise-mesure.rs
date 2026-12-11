//! Mesures de débit sur l'hôte (profil release) : CRC32C logiciel,
//! construction, lecture séquentielle d'un gros fichier, vérification
//! complète. `ardoise-mesure [Mio]` (64 par défaut). Volume en mémoire :
//! on mesure le code d'Ardoise, pas le disque.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::arithmetic_side_effects
)]

use std::time::Instant;

use ardoise_core::{
    Budget, BuildOptions, CheckLimits, Dir, Entry, Filesystem, MemDevice, build, check,
};
use ardoise_format::crc32c::crc32c;
use ardoise_fuzz::rng::Rng;

fn rate(bytes: usize, t: f64) -> String {
    format!("{:.0} Mio/s", bytes as f64 / t / (1024.0 * 1024.0))
}

fn main() {
    let mib: usize = std::env::args()
        .nth(1)
        .map_or(64, |s| s.parse().expect("Mio"));
    let len = mib * 1024 * 1024;
    let data = Rng::new(7).bytes(len);

    let t = Instant::now();
    let mut acc = 0u32;
    for _ in 0..4 {
        acc = acc.wrapping_add(crc32c(&data));
    }
    let dt = t.elapsed().as_secs_f64();
    println!(
        "crc32c (logiciel, slicing-by-8) : {}  [{acc:08x}]",
        rate(4 * len, dt)
    );

    let mut root = Dir::new();
    root.entries
        .insert(b"gros".to_vec(), Entry::File(data.clone()));
    let mut small = Dir::new();
    for i in 0..2000u32 {
        small.entries.insert(
            format!("f{i:05}").into_bytes(),
            Entry::File(vec![i as u8; 1000]),
        );
    }
    root.entries.insert(b"petits".to_vec(), Entry::Dir(small));
    let blocks = (len / 4096) as u64 * 102 / 100 + 4096;
    let mut dev = MemDevice::new(blocks);
    let t = Instant::now();
    build(
        &mut dev,
        &root,
        &BuildOptions {
            total_blocks: blocks,
            uuid: [7; 16],
            time: 1,
            reserved_blocks: None,
        },
    )
    .expect("construction");
    let dt = t.elapsed().as_secs_f64();
    println!(
        "mkfs ({mib} Mio + 2 000 petits fichiers) : {:.3} s, {}",
        dt,
        rate(len, dt)
    );

    let fs = Filesystem::mount(&dev).expect("montage");
    let mut b = Budget::new(u64::MAX);
    let (id, _) = fs
        .lookup(ardoise_format::OBJ_ROOT, b"gros", &mut b)
        .expect("gros");
    let mut buf = vec![0u8; 1 << 20];
    let t = Instant::now();
    let mut off = 0u64;
    let mut sum = 0u64;
    loop {
        let n = fs.read_at(id, off, &mut buf, &mut b).expect("lecture");
        if n == 0 {
            break;
        }
        sum = sum.wrapping_add(buf.first().copied().map_or(0, u64::from));
        off += n as u64;
    }
    let dt = t.elapsed().as_secs_f64();
    assert_eq!(off as usize, len);
    println!(
        "lecture séquentielle (tampon 1 Mio, sommes vérifiées) : {}  [{sum}]",
        rate(len, dt)
    );

    let (dir, _) = fs
        .lookup(ardoise_format::OBJ_ROOT, b"petits", &mut b)
        .expect("petits");
    let t = Instant::now();
    for i in 0..2000u32 {
        let name = format!("f{i:05}");
        fs.lookup(dir, name.as_bytes(), &mut b).expect("recherche");
    }
    let dt = t.elapsed().as_secs_f64();
    println!(
        "recherche dans un dossier de 2 000 entrées : {:.2} µs",
        dt / 2000.0 * 1e6
    );

    let t = Instant::now();
    let report = check(&fs, &CheckLimits::default());
    let dt = t.elapsed().as_secs_f64();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    println!(
        "check complet : {:.3} s, {} blocs lus, {}",
        dt,
        report.blocks_read,
        rate(report.blocks_read as usize * 4096, dt)
    );
}
