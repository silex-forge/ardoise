//! Mesures de débit sur l'hôte (profil release) : CRC32C logiciel,
//! construction, lecture séquentielle d'un gros fichier, vérification
//! complète, puis l'écriture : validation d'un fichier de 1 Mio et blocs
//! écrits par opération validée. `ardoise-mesure [Mio]` (64 par défaut). Volume en mémoire :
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
    Budget, BuildOptions, CheckLimits, Dir, Entry, Filesystem, FsWriter, MemDevice, WriteOptions,
    build, check,
};
use ardoise_format::crc32c::crc32c;
use ardoise_format::{OBJ_ROOT, ObjectKind};
use ardoise_fuzz::rng::{Rng, RngExt};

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

    // Écriture : chaque opération est suivie de sa validation ; on compte
    // les blocs que la validation écrit, superbloc et miroir compris.
    let mut w = FsWriter::mount(dev, WriteOptions::default()).expect("montage en écriture");
    let b = || Budget::new(u64::MAX);
    let one = Rng::new(9).bytes(1 << 20);
    let f = w
        .create(OBJ_ROOT, b"mesure", ObjectKind::File, &mut b())
        .expect("création");
    let t = Instant::now();
    w.write_at(f, 0, &one, &mut b()).expect("écriture");
    let prepared = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let r = w.sync().expect("validation");
    let dt = t.elapsed().as_secs_f64();
    println!(
        "fichier neuf de 1 Mio : écriture en mémoire {:.2} ms, sync {:.2} ms ({}), {} blocs écrits dont 256 de données",
        prepared * 1e3,
        dt * 1e3,
        rate(one.len(), dt),
        r.blocks_written
    );
    let cost = |label: &str, w: &mut FsWriter<MemDevice>| {
        let t = Instant::now();
        let r = w.sync().expect("validation");
        println!(
            "  {label} : {} blocs écrits, sync {:.2} ms",
            r.blocks_written,
            t.elapsed().as_secs_f64() * 1e3
        );
    };
    println!(
        "blocs écrits par opération validée (volume de {blocks} blocs, dossier « petits » de 2 000 entrées) :"
    );
    w.create(OBJ_ROOT, b"vide", ObjectKind::File, &mut b())
        .expect("création");
    cost("créer un fichier vide à la racine", &mut w);
    w.create(dir, b"nouveau", ObjectKind::File, &mut b())
        .expect("création");
    cost("créer un fichier vide dans « petits »", &mut w);
    w.create(dir, b"sous-dossier", ObjectKind::Directory, &mut b())
        .expect("création");
    cost("créer un dossier dans « petits »", &mut w);
    w.write_at(f, 500_000, b"x", &mut b()).expect("écriture");
    cost("récrire un octet du fichier de 1 Mio", &mut w);
    w.write_at(f, 1 << 20, one.get(..4096).expect("4 Kio"), &mut b())
        .expect("écriture");
    cost("ajouter 4 Kio à sa fin", &mut w);
    w.write_at(id, 10 << 20, b"x", &mut b()).expect("écriture");
    cost(&format!("récrire un octet du fichier de {mib} Mio"), &mut w);
    w.rename(
        (dir, b"f00007"),
        (dir, "renommé".as_bytes()),
        false,
        &mut b(),
    )
    .expect("renommage");
    cost("renommer dans « petits »", &mut w);
    w.rename((dir, b"f00008"), (OBJ_ROOT, b"vide"), true, &mut b())
        .expect("renommage");
    cost("renommer vers la racine en remplaçant", &mut w);
    w.remove(dir, b"f00009", &mut b()).expect("suppression");
    cost("supprimer un petit fichier", &mut w);
    w.remove(OBJ_ROOT, b"mesure", &mut b())
        .expect("suppression");
    cost("supprimer le fichier de 1 Mio", &mut w);
    let fs = Filesystem::mount(w.committed().device()).expect("montage");
    let report = check(&fs, &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    println!(
        "volume sain après les écritures (génération {})",
        fs.superblock().generation
    );
}
