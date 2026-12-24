//! Cible `derive` : des poignées dérivées sous des demandes hostiles.
//!
//! Un volume en mémoire porte `home/Documents` et, à côté, des fichiers
//! marqués `SECRET`. L'appelant nommé 1 tient `home` ; il dérive
//! `Documents`, en écriture ou non. Chaque cas envoie ensuite une suite de
//! demandes tirées au hasard (chemins pièges, dérivations, renoncements,
//! écritures), chacune par une des poignées dérivées connues, vivantes ou
//! non. Invariants : aucune réponse ne porte un octet d'à côté ; une
//! poignée en lecture seule, ni rien de ce qui en descend, n'écrit jamais
//! ni ne dérive en écriture ; une poignée rendue ne sert plus ; une
//! étiquette n'est jamais donnée deux fois ; à la fin, tout ce qui est hors
//! de `Documents` est intact.

use ardoise_core::{BuildOptions, Dir, Entry, FsWriter, MemDevice, WriteOptions, build};
use ardoise_proto::{DATA_MAX, OpenFlags, Status, Words};
use ardoise_serve::{ArdoiseVolume, DERIVED, Server};

use crate::rng::{Rng, RngExt};
use crate::targets::Outcome;

type Served = Server<ArdoiseVolume<MemDevice>>;

const OPEN: u64 = 1;
const CLOSE: u64 = 2;
const WRITE: u64 = 4;
const STAT: u64 = 7;
const MAKE_DIR: u64 = 8;
const RENAME: u64 = 9;
const REMOVE: u64 = 10;
const DERIVE: u64 = 13;
const RELEASE: u64 = 14;

/// Ce que le cas sait d'une poignée dérivée.
#[derive(Clone, Copy, Debug)]
struct Known {
    tag: u64,
    write: bool,
    alive: bool,
}

fn file(content: &[u8]) -> Entry {
    Entry::File(content.to_vec())
}

fn dir(entries: Vec<(&[u8], Entry)>) -> Entry {
    let mut d = Dir::new();
    for (name, entry) in entries {
        d.entries.insert(name.to_vec(), entry);
    }
    Entry::Dir(d)
}

fn world() -> Served {
    let Entry::Dir(root) = dir(vec![
        (
            b"home",
            dir(vec![
                (b"secret.txt", file(b"SECRET-home")),
                (
                    b"Documents",
                    dir(vec![
                        (b"a.txt", file(b"a")),
                        (b"sous", dir(vec![(b"b.txt", file(b"b"))])),
                    ]),
                ),
            ]),
        ),
        (b"autre", dir(vec![(b"x.txt", file(b"SECRET-autre"))])),
    ]) else {
        unreachable!("un dossier")
    };
    let mut device = MemDevice::new(512);
    let options = BuildOptions {
        total_blocks: 512,
        uuid: [3; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &root, &options).expect("volume d'essai");
    let writer = FsWriter::mount(device, WriteOptions::default()).expect("monté");
    let mut server = Server::new(ArdoiseVolume::new(writer));
    server.grant(1, b"home", true).expect("home");
    server.grant(2, b"autre", true).expect("autre");
    server.allow_derive(0);
    server
}

/// Ce qui est hors de `Documents` : le contenu des deux secrets et les
/// noms de `home` et d'`autre`, vus par leurs appelants nommés.
fn outside(server: &mut Served) -> Vec<(u64, Words, Vec<u8>)> {
    let mut seen = Vec::new();
    for (caller, path) in [(1, b"secret.txt".as_slice()), (2, b"x.txt")] {
        let mut out = [0; DATA_MAX];
        let (words, _) = server.serve(caller, [OPEN, 0, 0, 0], path, 0, &mut out);
        let (data, len) = server.serve(caller, [3, words[1], 0, 64], b"", 0, &mut out);
        seen.push((caller, data, out[..len].to_vec()));
        server.serve(caller, [CLOSE, words[1], 0, 0], b"", 0, &mut out);
    }
    for (caller, path) in [(1, b"".as_slice()), (1, b"Documents"), (2, b"")] {
        let mut out = [0; DATA_MAX];
        let (meta, len) = server.serve(caller, [STAT, 0, 0, 0], path, 0, &mut out);
        // La taille d'un dossier est son nombre d'entrées : `Documents`
        // lui-même peut changer de contenu, pas de nom ni de place.
        let meta = if path == b"Documents" {
            [meta[0], meta[1], 0, 0]
        } else {
            meta
        };
        seen.push((caller, meta, out[..len].to_vec()));
    }
    seen
}

/// Un chemin : des noms valides du volume ou des pièges.
fn path(rng: &mut Rng) -> Vec<u8> {
    const VALID: [&[u8]; 8] = [
        b"a.txt",
        b"sous",
        b"b.txt",
        b"secret.txt",
        b"Documents",
        b"home",
        b"x.txt",
        b"n",
    ];
    const TRAPS: [&[u8]; 5] = [b"..", b".", b"", b"\0", b"\xC3"];
    let mut p = Vec::new();
    if rng.one_in(8) {
        p.push(b'/');
    }
    for i in 0..rng.below(4) {
        if i > 0 {
            p.push(b'/');
        }
        if rng.one_in(5) {
            p.extend_from_slice(rng.pick(&TRAPS));
        } else {
            p.extend_from_slice(rng.pick(&VALID));
        }
    }
    p
}

/// L'opération écrit-elle (ou dérive-t-elle en écriture) ?
fn writes(words: Words) -> bool {
    match words[0] {
        OPEN => words[1] & u64::from(OpenFlags::WRITE.bits()) != 0,
        MAKE_DIR | RENAME | REMOVE | WRITE | 5 => true,
        DERIVE => words[1] == 1,
        _ => false,
    }
}

/// Un cas de la cible `derive`.
///
/// # Panics
/// Si un invariant est violé.
pub fn derive(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let mut server = world();
    let before = outside(&mut server);
    let mut out = [0; DATA_MAX];
    let first_write = rng.one_in(2);
    let words = [DERIVE, u64::from(first_write), 0, 0];
    let (reply, _) = server.serve(1, words, b"Documents", 0, &mut out);
    assert_eq!(reply, [0, 1, 0, 0], "première dérivation");
    let tag = server.take_given().expect("étiquette donnée");
    let mut known = vec![Known {
        tag,
        write: first_write,
        alive: true,
    }];
    let mut served = 0u32;
    for _ in 0..rng.below(40) {
        let who = rng.pick(&known);
        let op = rng.pick(&[OPEN, STAT, MAKE_DIR, RENAME, REMOVE, DERIVE, RELEASE, WRITE]);
        let mut data = path(&mut rng);
        let mut words: Words = [op, 0, 0, 0];
        match op {
            OPEN => words[1] = rng.pick(&[0, 16, 17, 8, 19, 20]),
            RENAME => {
                words[1] = data.len() as u64;
                words[2] = rng.below(2);
                data.extend(path(&mut rng));
            }
            DERIVE => words[1] = rng.below(2),
            RELEASE => data.clear(),
            WRITE => {
                // Une poignée ouverte au hasard : souvent invalide.
                words[1] = rng.below(0x400);
                let len = 1 + rng.index(8);
                data = rng.bytes(len);
            }
            _ => {}
        }
        data.truncate(DATA_MAX);
        let (reply, len) = server.serve(who.tag, words, &data, 0, &mut out);
        let shown = &out[..len];
        assert!(
            !shown.windows(6).any(|w| w == b"SECRET"),
            "octets d'à côté pour {who:?} : {words:?} {data:?}"
        );
        if !who.alive {
            // Refusée : mal formée d'abord, sinon faute de droit.
            assert!(
                [
                    Status::Denied,
                    Status::BadRequest,
                    Status::InvalidName,
                    Status::BadHandle
                ]
                .iter()
                .any(|s| s.code() == reply[0]),
                "poignée rendue servie : {reply:?}"
            );
        }
        if !who.write && writes(words) {
            assert_ne!(reply[0], 0, "écriture par une poignée en lecture seule");
        }
        if reply[0] == 0 {
            served += 1;
        }
        if op == OPEN && reply[0] == 0 {
            server.serve(who.tag, [CLOSE, reply[1], 0, 0], b"", 0, &mut out);
        }
        if let Some(tag) = server.take_given() {
            assert!(
                tag & DERIVED != 0 && known.iter().all(|k| k.tag != tag),
                "étiquette redonnée"
            );
            known.push(Known {
                tag,
                write: words[1] == 1,
                alive: true,
            });
        }
        while let Some(gone) = server.take_revoked() {
            for k in &mut known {
                if k.tag == gone {
                    k.alive = false;
                }
            }
        }
    }
    assert_eq!(outside(&mut server), before, "hors de Documents");
    let alive = known.iter().filter(|k| k.alive).count();
    Outcome::plain(format!(
        "served:{},derived:{},alive:{}",
        served.min(4),
        known.len().min(4),
        alive.min(4)
    ))
}
