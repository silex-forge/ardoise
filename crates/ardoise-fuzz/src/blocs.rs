//! Cible `blocs` (0.20.0) : les demandes nouvelles sous des messages
//! hostiles — métadonnées et listes datées, espace, copie côté service,
//! écritures sous un nom d'à côté — mêlées à des messages mal faits pour
//! les opérations 6, 7, 22 et 23.
//!
//! Un modèle tient le contenu de chaque fichier de `home`. Invariants :
//! toute réponse est une réponse du protocole pour la demande décodée ;
//! une demande refusée est sans effet (le modèle n'en tient pas compte, et
//! à la fin chaque fichier est relu et comparé) ; une copie faite copie
//! exactement ce que dit le modèle, jamais plus que la source n'en a ;
//! une date rendue est inconnue ou une heure que le service a reçue,
//! jamais inventée ; l'espace dit `free ≤ total` ; un nom d'à côté n'est
//! jamais listé ; l'appelant en lecture seule n'écrit rien.

use std::collections::BTreeMap;

use ardoise_core::{BuildOptions, Dir, Entry, FsWriter, MemDevice, WriteOptions, build};
use ardoise_proto::{COPY_MAX, DATA_MAX, Expect, REPLACE_SUFFIX, Reply, Request, Words};
use ardoise_serve::{ArdoiseVolume, Server};

use crate::rng::{Rng, RngExt};
use crate::targets::Outcome;

type Served = Server<ArdoiseVolume<MemDevice>>;

const OPEN: u64 = 1;
const CLOSE: u64 = 2;
const READ: u64 = 3;
const WRITE: u64 = 4;
const LIST: u64 = 6;
const STAT: u64 = 7;
const RENAME: u64 = 9;
const SYNC: u64 = 11;
const SPACE: u64 = 22;
const COPY: u64 = 23;

/// Heure de la construction.
const BUILT: u64 = 1;
/// Écrivain, et lecteur seul, de `home`.
const WRITER: u64 = 1;
const READER: u64 = 3;
/// Les fichiers du cas (`g` et `g.~sfs` n'existent pas au départ).
const NAMES: [&[u8]; 4] = [b"f", b"e", b"g", b"g.~sfs"];
/// Bornes d'un décalage tiré : le modèle reste petit.
const SPAN: u64 = 96 << 10;

fn world() -> (Served, BTreeMap<Vec<u8>, Vec<u8>>) {
    let f: Vec<u8> = (0..3000u32).map(|i| (i * 7) as u8).collect();
    let e: Vec<u8> = (0..20_000u32)
        .map(|i| ((i * 13) ^ (i >> 8)) as u8)
        .collect();
    let mut home = Dir::new();
    home.entries.insert(b"f".to_vec(), Entry::File(f.clone()));
    home.entries.insert(b"e".to_vec(), Entry::File(e.clone()));
    let mut root = Dir::new();
    root.entries.insert(b"home".to_vec(), Entry::Dir(home));
    let mut device = MemDevice::new(1024);
    let options = BuildOptions {
        total_blocks: 1024,
        uuid: [5; 16],
        time: BUILT,
        reserved_blocks: None,
    };
    build(&mut device, &root, &options).expect("volume d'essai");
    let writer = FsWriter::mount(device, WriteOptions::default()).expect("monté");
    let mut server = Server::new(ArdoiseVolume::new(writer));
    server.grant(WRITER, b"home", true).expect("home");
    server
        .grant(READER, b"home", false)
        .expect("home en lecture");
    let mut model = BTreeMap::new();
    model.insert(b"f".to_vec(), f);
    model.insert(b"e".to_vec(), e);
    (server, model)
}

/// Une poignée ouverte par le cas.
#[derive(Clone, Debug)]
struct Held {
    caller: u64,
    handle: u64,
    name: Vec<u8>,
    write: bool,
}

/// Écrit `data` à `at` dans `content`, des zéros comblant l'écart.
fn place(content: &mut Vec<u8>, at: u64, data: &[u8]) {
    let at = usize::try_from(at).expect("petit décalage");
    if content.len() < at + data.len() {
        content.resize(at + data.len(), 0);
    }
    content[at..at + data.len()].copy_from_slice(data);
}

fn offset(rng: &mut Rng, size: usize) -> u64 {
    match rng.below(6) {
        0 => 0,
        1 => size as u64,
        2 => (size as u64).saturating_sub(1 + rng.below(300)),
        3 => u64::MAX - rng.below(4),
        // Au-delà de ce que le format admet (2⁴⁴ octets) : toujours refusé,
        // le modèle reste petit.
        4 => 1 << (45 + rng.below(18)),
        _ => rng.below(SPAN),
    }
}

/// Envoie un message ; vérifie que la réponse est du protocole.
fn send(server: &mut Served, caller: u64, words: Words, data: &[u8], now: u64) -> (Words, Vec<u8>) {
    let mut out = [0; DATA_MAX];
    let (reply, len) = server.serve(caller, words, data, now, &mut out);
    let bytes = out[..len].to_vec();
    let expect = Request::decode(words, data).map_or(Expect::Done, |r| r.expect());
    assert!(
        Reply::decode(expect, reply, &bytes).is_some(),
        "réponse hors du protocole : {words:?} → {reply:?}"
    );
    (reply, bytes)
}

/// Un listage retire le nom d'à côté que plus personne ne tient : le
/// modèle le suit.
fn forget_swept(server: &mut Served, model: &mut BTreeMap<Vec<u8>, Vec<u8>>) {
    let side = b"g.~sfs";
    let (reply, _) = send(server, WRITER, [STAT, 0, 0, 0], side, 0);
    if reply[0] != 0 {
        model.remove(side.as_slice());
    }
}

/// Un cas de la cible `blocs`.
///
/// # Panics
/// Si un invariant est violé.
pub fn blocs(seed: u64) -> Outcome {
    let mut rng = Rng::new(seed);
    let (mut server, mut model) = world();
    let mut held: Vec<Held> = Vec::new();
    // Heures reçues par le service : une date rendue en vient, ou est
    // inconnue.
    let mut clocks = vec![0, BUILT];
    let mut copied = 0u64;
    let mut refused = 0u32;
    for _ in 0..rng.below(48) {
        let now = if rng.one_in(4) {
            0
        } else {
            1_000 + rng.below(1000)
        };
        clocks.push(now);
        let caller = if rng.one_in(5) { READER } else { WRITER };
        let mut words: Words = [0; 4];
        let mut data = Vec::new();
        let op = rng.pick(&[
            OPEN, OPEN, WRITE, LIST, STAT, SPACE, COPY, COPY, RENAME, SYNC, CLOSE,
        ]);
        words[0] = op;
        let pick = |rng: &mut Rng, held: &[Held]| {
            if held.is_empty() || rng.one_in(8) {
                rng.below(40)
            } else {
                held[rng.index(held.len())].handle
            }
        };
        match op {
            OPEN => {
                // Lecture, écriture, création exclusive (un nom d'à côté
                // compris), ou le dossier.
                let name = rng.pick(&NAMES).to_vec();
                words[1] = rng.pick(&[0, 16, 17, 19, 8]);
                data = if words[1] == 8 { Vec::new() } else { name };
            }
            CLOSE => words[1] = pick(&mut rng, &held),
            WRITE => {
                words[1] = pick(&mut rng, &held);
                words[2] = rng.below(SPAN);
                let len = 1 + rng.index(DATA_MAX);
                data = rng.bytes(len);
            }
            LIST => {
                words[1] = pick(&mut rng, &held);
                words[2] = rng.below(3);
                if rng.one_in(3) {
                    data = rng.pick(&NAMES).to_vec();
                }
            }
            STAT => {
                words[1] = if rng.one_in(2) {
                    0
                } else {
                    pick(&mut rng, &held)
                };
                words[2] = rng.below(3);
                if words[1] == 0 {
                    data = rng.pick(&NAMES).to_vec();
                }
            }
            SPACE => {
                if rng.one_in(6) {
                    words[rng.index(3) + 1] = rng.next_u64();
                }
                if rng.one_in(6) {
                    let len = rng.index(8);
                    data = rng.bytes(len);
                }
            }
            COPY => {
                words[1] = pick(&mut rng, &held);
                words[2] = pick(&mut rng, &held);
                words[3] = match rng.below(5) {
                    0 => 0,
                    1 => u64::from(COPY_MAX) + rng.below(3),
                    _ => 1 + rng.below(30_000),
                };
                let size = |h: u64| {
                    held.iter()
                        .find(|x| x.handle == h)
                        .and_then(|x| model.get(&x.name))
                        .map_or(0, Vec::len)
                };
                let from = offset(&mut rng, size(words[1]));
                let to = offset(&mut rng, size(words[2]));
                data.extend_from_slice(&from.to_le_bytes());
                data.extend_from_slice(&to.to_le_bytes());
                if rng.one_in(10) {
                    data.truncate(rng.index(16));
                }
            }
            RENAME => {
                // Installer un nom d'à côté, ou le contraire.
                let (from, to): (&[u8], &[u8]) = if rng.one_in(2) {
                    (b"g.~sfs", b"g")
                } else {
                    (b"f", b"g")
                };
                words[1] = from.len() as u64;
                words[2] = rng.below(2);
                data = [from, to].concat();
            }
            _ => {}
        }
        let (reply, bytes) = send(&mut server, caller, words, &data, now);
        let ok = reply[0] == 0;
        if !ok {
            refused += 1;
        }
        if caller == READER && ok {
            assert!(
                !(matches!(op, WRITE | COPY | RENAME) || (op == OPEN && words[1] & 16 != 0)),
                "le lecteur seul a écrit : {words:?}"
            );
        }
        let request = Request::decode(words, &data);
        match (op, ok) {
            (OPEN, true) => {
                let name = data.clone();
                if words[1] != 8 {
                    model.entry(name.clone()).or_default();
                }
                held.push(Held {
                    caller,
                    handle: reply[1],
                    name,
                    write: words[1] & 16 != 0,
                });
            }
            (CLOSE, true) => held.retain(|h| !(h.handle == words[1] && h.caller == caller)),
            (WRITE, true) => {
                let h = held
                    .iter()
                    .find(|h| h.handle == words[1] && h.caller == caller);
                let h = h.expect("écriture par une poignée connue").clone();
                assert!(h.write, "écriture par une poignée en lecture");
                place(model.get_mut(&h.name).expect("modèle"), words[2], &data);
            }
            (COPY, true) => {
                let Ok(Request::Copy {
                    from,
                    from_offset,
                    to,
                    to_offset,
                    len,
                }) = request
                else {
                    panic!("copie faite d'une demande mal faite : {words:?}");
                };
                let n = reply[1];
                assert!(n <= u64::from(len), "copie au-delà de la demande");
                let source = held
                    .iter()
                    .find(|h| h.handle == u64::from(from.raw()) && h.caller == caller)
                    .expect("source connue");
                let target = held
                    .iter()
                    .find(|h| h.handle == u64::from(to.raw()) && h.caller == caller)
                    .expect("destination connue")
                    .clone();
                assert!(target.write, "copie vers une poignée en lecture");
                let src = model[&source.name].clone();
                let available = (src.len() as u64).saturating_sub(from_offset);
                assert!(n <= available, "copie au-delà de la source");
                let start = usize::try_from(from_offset).unwrap_or(usize::MAX);
                if n > 0 {
                    let piece = &src[start..start + n as usize];
                    place(
                        model.get_mut(&target.name).expect("modèle"),
                        to_offset,
                        piece,
                    );
                }
                copied += n;
            }
            (RENAME, true) => {
                let from = data[..words[1] as usize].to_vec();
                let to = data[words[1] as usize..].to_vec();
                let content = model.remove(&from).expect("source du renommage");
                model.insert(to.clone(), content);
                for h in &mut held {
                    if h.name == from {
                        h.name.clone_from(&to);
                    }
                }
            }
            (LIST, true) if reply[1] != 0 => {
                assert!(!bytes.ends_with(REPLACE_SUFFIX), "nom d'à côté listé");
                forget_swept(&mut server, &mut model);
                if words[2] == 1 {
                    assert!(clocks.contains(&reply[2]), "création inventée : {reply:?}");
                }
                assert!(
                    clocks.contains(&reply[3]),
                    "modification inventée : {reply:?}"
                );
            }
            (STAT, true) => {
                if words[2] == 1 {
                    assert!(clocks.contains(&reply[2]), "création inventée : {reply:?}");
                }
                assert!(
                    clocks.contains(&reply[3]),
                    "modification inventée : {reply:?}"
                );
            }
            (SPACE, true) => assert!(reply[2] <= reply[1], "plus de libre que de volume"),
            (LIST, true) => forget_swept(&mut server, &mut model),
            _ => {}
        }
    }
    // Rien d'autre n'a changé : chaque fichier est relu et comparé.
    for (name, content) in &model {
        let (opened, _) = send(&mut server, WRITER, [OPEN, 0, 0, 0], name, 0);
        if opened[0] != 0 {
            assert!(content.is_empty(), "{name:?} absent, modèle non vide");
            continue;
        }
        let mut got = Vec::new();
        loop {
            let at = got.len() as u64;
            let (r, bytes) = send(&mut server, WRITER, [READ, opened[1], at, 256], b"", 0);
            assert_eq!(r[0], 0, "lecture de {name:?}");
            got.extend_from_slice(&bytes);
            if bytes.len() < 256 {
                break;
            }
        }
        assert!(
            got == *content,
            "contenu de {name:?} : {} octets, modèle {}",
            got.len(),
            content.len()
        );
        send(&mut server, WRITER, [CLOSE, opened[1], 0, 0], b"", 0);
    }
    Outcome::plain(format!(
        "copied:{},refused:{}",
        u64::from(copied > 0),
        refused.min(4)
    ))
}
