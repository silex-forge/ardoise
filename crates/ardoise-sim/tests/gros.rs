//! Coupures de courant au milieu d'une grosse écriture (0.20.0), par le
//! vrai client et le vrai service : le fichier est écrit sous son nom
//! d'à côté (`Client::stage`), en plusieurs validations (la mémoire en
//! attente du service est petite), puis installé par un renommage. Après
//! une coupure à n'importe quel événement, quel que soit le sort des
//! écritures non vidées : le volume est sain, et sous son nom final le
//! fichier est l'ancien contenu entier ou le nouveau entier, jamais un
//! mélange ni un début. Le fichier d'à côté, s'il est là, est un début du
//! nouveau contenu ; listé, il est tu.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::cell::RefCell;
use std::rc::Rc;

use ardoise_core::{
    BlockDevice, Budget, CheckLimits, Error, Filesystem, FsWriter, MemDevice, WriteOptions, check,
};
use ardoise_format::{OBJ_ROOT, ObjectKind};
use ardoise_proto::{Client, DATA_MAX, Link, Words};
use ardoise_serve::{ArdoiseVolume, Server};
use ardoise_sim::world::empty;
use ardoise_sim::{Limits, SimDisk};

type Shared = Rc<RefCell<Server<ArdoiseVolume<SimDisk>>>>;

struct Loop(Shared);

impl Link for Loop {
    type Error = ();

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), ()> {
        Ok(self.0.borrow_mut().serve(1, words, data, 1_000, reply))
    }
}

fn budget() -> Budget {
    Budget::new(1 << 20)
}

const OLD: &[u8] = b"ancien contenu, entier";
/// 384 Kio : trois validations au moins sous 128 Kio de mémoire en attente
/// (au moins une étendue récrite entière, 64 Kio, doit y tenir).
const LEN: usize = 384 << 10;

fn new_content() -> Vec<u8> {
    (0..LEN)
        .map(|i| (i.wrapping_mul(197) ^ (i >> 9)) as u8)
        .collect()
}

fn read<D: BlockDevice>(fs: &Filesystem<D>, path: &[u8]) -> Result<Vec<u8>, Error> {
    let (id, _) = fs.resolve(path, &mut budget())?;
    let size = fs.stat(id, &mut budget())?.size;
    let mut out = vec![0; size as usize];
    let n = fs.read_at(id, 0, &mut out, &mut budget())?;
    out.truncate(n);
    Ok(out)
}

#[test]
fn a_power_cut_never_shows_a_half_written_file_under_its_name() {
    // Volume de 4 Mio : `home/gros.bin` y porte l'ancien contenu.
    let mut w = FsWriter::mount(empty(1024), WriteOptions::default()).unwrap();
    let home = w
        .create(OBJ_ROOT, b"home", ObjectKind::Directory, &mut budget())
        .unwrap();
    let f = w
        .create(home, b"gros.bin", ObjectKind::File, &mut budget())
        .unwrap();
    w.write_at(f, 0, OLD, &mut budget()).unwrap();
    w.sync().unwrap();
    let base = w.into_device();

    let options = WriteOptions {
        max_pending: 128 << 10,
        ..WriteOptions::default()
    };
    let w = FsWriter::mount(SimDisk::new(base), options).unwrap();
    let server: Shared = Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(w))));
    server.borrow_mut().grant(1, b"home", true).unwrap();
    let mut c = Client::new(Loop(Rc::clone(&server)));
    let data = new_content();
    let staged = c.stage(b"gros.bin").unwrap();
    // Par tranches de 16 Kio, comme une copie avec sa barre d'avancement.
    for (i, chunk) in data.chunks(16 << 10).enumerate() {
        c.write(staged.handle, (i * (16 << 10)) as u64, chunk)
            .unwrap();
    }
    c.install(&staged, true).unwrap();
    c.sync().unwrap();
    drop(c);

    let w = Rc::try_unwrap(server)
        .ok()
        .unwrap()
        .into_inner()
        .into_volume()
        .into_writer();
    let disk = w.committed().device();
    let limits = Limits {
        max_choices: 32,
        torn: true,
        seed: 7,
    };
    let (mut old, mut new, mut partial, mut states) = (0u64, 0u64, 0u64, 0u64);
    for cut in 0..disk.cuts() {
        disk.cut_states(cut, limits).visit(|_, image: &MemDevice| {
            states += 1;
            let fs = Filesystem::mount(image).expect("montage après coupure");
            let report = check(&fs, &CheckLimits::default());
            assert!(
                report.errors.is_empty(),
                "coupure {cut} : {:?}",
                report.errors
            );
            let content = read(&fs, b"home/gros.bin").unwrap();
            if content == OLD {
                old += 1;
            } else {
                assert!(
                    content == data,
                    "coupure {cut} : contenu mêlé ({} octets)",
                    content.len()
                );
                new += 1;
            }
            match read(&fs, b"home/gros.bin.~sfs") {
                Ok(side) => {
                    assert!(side.len() <= LEN);
                    // Un trou laissé par une tranche pas encore validée
                    // se lit en zéros : le reste est le nouveau contenu.
                    for (i, (a, b)) in side.iter().zip(&data).enumerate() {
                        assert!(a == b || *a == 0, "coupure {cut} : octet {i}");
                    }
                    if side.len() < LEN {
                        partial += 1;
                    }
                }
                Err(Error::NotFound) => {}
                Err(e) => panic!("coupure {cut} : {e:?}"),
            }
        });
    }
    // Coupé avant, pendant et après : chaque cas a été vu.
    assert!(old > 0 && new > 0 && partial > 0, "{old} {new} {partial}");
    assert!(states > 100, "{states} états");
}
