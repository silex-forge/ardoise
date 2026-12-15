//! Mesure S1 : ce que coûte une écriture quand l'espace libre est en
//! miettes. `ardoise-s1 [Mio]` (256 par défaut).
//!
//! Le volume est rempli de fichiers d'un bloc, puis un sur deux est
//! supprimé : il ne reste que des blocs libres isolés. On y écrit alors un
//! fichier de 1 Mio puis un de 8 Mio, validés, et l'on compte le temps, les
//! blocs relus du périphérique et les blocs écrits ; les mêmes écritures
//! sur un volume neuf de même taille donnent la référence. Volume en
//! mémoire : on mesure le code d'Ardoise, pas le disque.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::arithmetic_side_effects,
    clippy::print_stdout
)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildOptions, Dir, Error, FsWriter, IoError, MemDevice,
    WriteOptions, build,
};
use ardoise_format::{Block, OBJ_ROOT, ObjectKind};

/// Périphérique en mémoire qui compte ses lectures.
struct Counting {
    inner: MemDevice,
    reads: Rc<Cell<u64>>,
}

impl BlockDevice for Counting {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.reads.set(self.reads.get() + 1);
        self.inner.read_block(index, buf)
    }
}

impl BlockDeviceMut for Counting {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        self.inner.write_block(index, data)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.inner.flush()
    }
}

fn budget() -> Budget {
    Budget::new(1 << 30)
}

fn fresh(blocks: u64) -> (FsWriter<Counting>, Rc<Cell<u64>>) {
    let mut inner = MemDevice::new(blocks);
    let options = BuildOptions {
        total_blocks: blocks,
        uuid: [5; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut inner, &Dir::new(), &options).unwrap();
    let reads = Rc::new(Cell::new(0));
    let device = Counting {
        inner,
        reads: Rc::clone(&reads),
    };
    (
        FsWriter::mount(device, WriteOptions::default()).unwrap(),
        reads,
    )
}

/// Écrit et valide un fichier de `mib` Mio ; dit ce que cela a coûté.
fn measure(
    writer: &mut FsWriter<Counting>,
    reads: &Cell<u64>,
    label: &str,
    name: &[u8],
    mib: usize,
) {
    let data = vec![0xA5u8; mib << 20];
    let before = reads.get();
    let t = Instant::now();
    let result = writer
        .create(OBJ_ROOT, name, ObjectKind::File, &mut budget())
        .and_then(|id| writer.write_at(id, 0, &data, &mut budget()))
        .and_then(|()| writer.sync());
    let dt = t.elapsed().as_secs_f64();
    let read = reads.get() - before;
    match result {
        Ok(report) => println!(
            "{label} : {mib} Mio validés en {:.1} ms, {read} blocs relus, {} blocs écrits",
            dt * 1e3,
            report.blocks_written
        ),
        Err(error) => {
            println!(
                "{label} : {mib} Mio REFUSÉS ({error:?}) après {:.1} ms, {read} blocs relus",
                dt * 1e3
            );
            let _ = writer.discard();
        }
    }
}

fn main() {
    let mib: u64 = std::env::args()
        .nth(1)
        .map_or(256, |s| s.parse().expect("Mio"));
    let blocks = mib * 256;

    let (mut writer, reads) = fresh(blocks);
    measure(&mut writer, &reads, "volume neuf     ", b"un", 1);
    measure(&mut writer, &reads, "volume neuf     ", b"huit", 8);
    drop(writer);

    let (mut writer, reads) = fresh(blocks);
    let dir = writer
        .create(OBJ_ROOT, b"p", ObjectKind::Directory, &mut budget())
        .unwrap();
    let block = [0x3Cu8; 4096];
    let t = Instant::now();
    let mut made = 0u32;
    let refusal = loop {
        let name = format!("f{made:07}");
        let step = writer
            .create(dir, name.as_bytes(), ObjectKind::File, &mut budget())
            .and_then(|id| writer.write_at(id, 0, &block, &mut budget()));
        let step = match step {
            Ok(()) if made % 256 == 255 => writer.sync().map(|_| ()),
            other => other,
        };
        match step {
            Ok(()) => made += 1,
            Err(error) => break error,
        }
    };
    let _ = writer.discard();
    let made = made / 256 * 256;
    println!(
        "rempli : {made} fichiers d'un bloc en {:.1} s (arrêt : {refusal:?})",
        t.elapsed().as_secs_f64()
    );
    let t = Instant::now();
    let mut removed = 0u32;
    for i in (0..made).step_by(2) {
        let name = format!("f{i:07}");
        match writer.remove(dir, name.as_bytes(), &mut budget()) {
            Ok(()) => removed += 1,
            Err(Error::NotFound) => {}
            Err(error) => panic!("suppression de {name} : {error:?}"),
        }
        if removed % 256 == 255 {
            writer.sync().unwrap();
        }
    }
    writer.sync().unwrap();
    println!(
        "émietté : {removed} fichiers supprimés (un sur deux) en {:.1} s",
        t.elapsed().as_secs_f64()
    );
    measure(&mut writer, &reads, "volume en miettes", b"un", 1);
    measure(&mut writer, &reads, "volume en miettes", b"huit", 8);
    measure(&mut writer, &reads, "volume en miettes", b"un-encore", 1);
}
