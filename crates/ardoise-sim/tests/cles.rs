//! Coupures de courant pendant les opérations de clés (0.19.0) :
//! activation, changement de phrase, rotation de la clé maîtresse. Après
//! une coupure à n'importe quel événement, quel que soit le sort des
//! écritures non vidées, le volume se monte, est sain, porte l'une des
//! générations validées, et la clé de cette génération ouvre tout le
//! contenu chiffré. Phrases d'essai publiques ; chaque état s'ouvre par la
//! clé de secours (sans Argon2id), chaque génération une fois par phrase.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::collections::BTreeMap;

use ardoise_core::{
    BlockDevice, Budget, CheckLimits, EntropySource, Error, Filesystem, FsWriter, KeyState,
    MemDevice, RandomError, Secret, WriteOptions, check,
};
use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};
use ardoise_sim::world::empty;
use ardoise_sim::{Limits, SimDisk};

const PHRASE: &[u8] = b"phrase d'essai des coupures";
const OTHER: &[u8] = b"autre phrase d'essai des coupures";

/// SplitMix64 à graine fixée.
struct Fixed(u64);

impl EntropySource for Fixed {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        for chunk in out.chunks_mut(8) {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
        Ok(())
    }
}

fn budget() -> Budget {
    Budget::new(1 << 20)
}

fn witness(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 131 % 251) as u8).collect()
}

const SECRET_LEN: usize = 3 * 4096 + 100;

fn mount<D: ardoise_core::BlockDeviceMut>(dev: D, seed: u64) -> FsWriter<D> {
    let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(seed))).unwrap();
    w
}

fn put<D: ardoise_core::BlockDeviceMut>(w: &mut FsWriter<D>, dir: u64, name: &[u8], data: &[u8]) {
    let b = &mut budget();
    let id = w.create(dir, name, ObjectKind::File, b).unwrap();
    w.write_at(id, 0, data, b).unwrap();
}

/// Un volume activé : `prive/secret` chiffré (étendues), `prive/court`
/// chiffré (en ligne), `clair` en clair.
fn activated() -> (MemDevice, [u8; 32]) {
    let mut w = mount(empty(512), 1);
    let recovery = w.activate(PHRASE).unwrap();
    let b = &mut budget();
    let prive = w
        .create(OBJ_ROOT, b"prive", ObjectKind::Directory, b)
        .unwrap();
    let d = w
        .create_encrypted_domain(u64::MAX, 0, 0, DomainKind::Config)
        .unwrap();
    w.set_domain(prive, d, b).unwrap();
    put(&mut w, prive, b"secret", &witness(SECRET_LEN));
    put(&mut w, prive, b"court", b"en ligne");
    put(&mut w, OBJ_ROOT, b"clair", b"lisible");
    w.sync().unwrap();
    (w.into_device(), recovery)
}

fn read<D: BlockDevice>(fs: &Filesystem<D>, path: &[u8]) -> Result<Vec<u8>, Error> {
    let (id, _) = fs.resolve(path, &mut budget())?;
    let size = fs.stat(id, &mut budget())?.size;
    let mut out = vec![0; size as usize];
    let n = fs.read_at(id, 0, &mut out, &mut budget())?;
    out.truncate(n);
    Ok(out)
}

/// Ce qu'une génération validée doit montrer.
struct Expected {
    recovery: [u8; 32],
    phrase: &'static [u8],
}

const ALL: Limits = Limits {
    max_choices: 1 << 12,
    torn: true,
    seed: 1,
};

/// Chaque état de chaque coupure : sain, d'une génération attendue, ouvert
/// par sa clé et non par celle d'une autre génération ; la phrase de
/// chaque génération est essayée une fois.
fn explore(disk: &SimDisk, expected: &BTreeMap<u64, Expected>) -> u64 {
    let mut phrase_seen = BTreeMap::new();
    let mut states = 0;
    for cut in 0..disk.cuts() {
        disk.cut_states(cut, ALL).visit(|_, image| {
            states += 1;
            let mut fs = Filesystem::mount(image).expect("montage après coupure");
            let report = check(&fs, &CheckLimits::default());
            assert!(
                report.errors.is_empty(),
                "coupure {cut} : {:?}",
                report.errors
            );
            let generation = fs.superblock().generation;
            let want = expected
                .get(&generation)
                .unwrap_or_else(|| panic!("coupure {cut} : génération {generation} inattendue"));
            assert_eq!(read(&fs, b"clair").unwrap(), b"lisible");
            assert_eq!(fs.key_state().unwrap(), KeyState::Locked);
            assert_eq!(read(&fs, b"prive/secret"), Err(Error::Locked));
            for (g, other) in expected {
                if *g != generation && other.recovery != want.recovery {
                    assert_eq!(
                        fs.unlock(Secret::Recovery(&other.recovery)),
                        Err(Error::BadSecret)
                    );
                }
            }
            fs.unlock(Secret::Recovery(&want.recovery)).unwrap();
            assert_eq!(read(&fs, b"prive/secret").unwrap(), witness(SECRET_LEN));
            assert_eq!(read(&fs, b"prive/court").unwrap(), b"en ligne");
            if phrase_seen.insert(generation, ()).is_none() {
                fs.lock();
                fs.unlock(Secret::Passphrase(want.phrase)).unwrap();
                assert_eq!(read(&fs, b"prive/court").unwrap(), b"en ligne");
            }
        });
    }
    states
}

#[test]
fn power_cuts_during_a_phrase_change_then_a_rotation() {
    let (base, first) = activated();
    let mut w = mount(SimDisk::new(base), 2);
    w.unlock(Secret::Recovery(&first)).unwrap();
    let mut expected = BTreeMap::new();
    let g0 = w.committed().superblock().generation;
    expected.insert(
        g0,
        Expected {
            recovery: first,
            phrase: PHRASE,
        },
    );
    // Chaque opération de clés fait deux générations (0.22.0, constat A6) :
    // la sienne, puis, les blocs libérés mis à zéro, celle qui remplace le
    // superbloc d'avant. Une coupure entre les deux — pendant l'effacement
    // — laisse la première, sous les secrets neufs déjà.
    w.change_passphrase(PHRASE, OTHER).unwrap();
    let g1 = w.committed().superblock().generation;
    for g in [g1 - 1, g1] {
        expected.insert(
            g,
            Expected {
                recovery: first,
                phrase: OTHER,
            },
        );
    }
    let (second, _) = w.rotate(OTHER, PHRASE).unwrap();
    let g2 = w.committed().superblock().generation;
    for g in [g2 - 1, g2] {
        expected.insert(
            g,
            Expected {
                recovery: second,
                phrase: PHRASE,
            },
        );
    }
    assert_eq!((g1, g2), (g0 + 2, g0 + 4));
    let states = explore(w.committed().device(), &expected);
    assert!(states > 10, "{states} états");
}

#[test]
fn power_cuts_during_activation_leave_the_clear_volume_or_the_encrypted_one() {
    let mut w = mount(empty(512), 3);
    put(&mut w, OBJ_ROOT, b"clair", b"lisible");
    w.sync().unwrap();
    let base = w.into_device();
    let mut w = mount(SimDisk::new(base), 4);
    let before = w.committed().superblock().generation;
    let recovery = w.activate(PHRASE).unwrap();
    let after = w.committed().superblock().generation;
    let disk = w.committed().device();
    let mut seen = [false; 2];
    for cut in 0..disk.cuts() {
        disk.cut_states(cut, ALL).visit(|_, image| {
            let mut fs = Filesystem::mount(image).expect("montage après coupure");
            assert!(check(&fs, &CheckLimits::default()).errors.is_empty());
            assert_eq!(read(&fs, b"clair").unwrap(), b"lisible");
            let g = fs.superblock().generation;
            if g == before {
                seen[0] = true;
                assert_eq!(fs.key_state().unwrap(), KeyState::Clear);
            } else {
                assert_eq!(g, after, "coupure {cut}");
                seen[1] = true;
                assert_eq!(fs.key_state().unwrap(), KeyState::Locked);
                fs.unlock(Secret::Recovery(&recovery)).unwrap();
            }
        });
    }
    assert_eq!(seen, [true, true]);
}

/// Le reformatage chiffré, tel que le service l'appelle (0.21.1, relecture
/// A1), coupé à chaque événement, sous tous les sorts des écritures non
/// vidées. Au redémarrage, le service examine la partition (`examine`,
/// `claim`) ; chaque état est l'un de ceux-ci, jamais un autre :
/// 1. l'ancien volume en clair, intact (coupure avant le premier
///    effacement de superbloc vidé) ;
/// 2. une partition vierge ou au formatage inachevé, que le service
///    reformate en clair : l'activation n'a pas eu lieu, et l'état des
///    clés le dit (`Clear`) ;
/// 3. le volume neuf, en clair et vide (coupure entre sa construction et
///    la validation de l'activation) : `Clear` aussi ;
/// 4. le volume neuf chiffré, que la phrase et la clé de secours ouvrent.
///
/// Jamais un volume abîmé, refusé ou étranger, jamais « chiffré » sans
/// que ses secrets l'ouvrent.
#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn power_cuts_during_the_reformat_leave_the_old_volume_a_blank_or_the_new_one() {
    use ardoise_disk::{Content, Fresh, Origin, claim, examine};
    let blocks = 256;
    let mut w = mount(empty(blocks), 7);
    put(&mut w, OBJ_ROOT, b"clair", b"lisible");
    w.sync().unwrap();
    let old_uuid = w.committed().superblock().uuid;
    let base = w.into_device();
    let mut w = mount(SimDisk::new(base), 8);
    let recovery = w.reformat_encrypted(PHRASE, 9_000).unwrap();
    let new_uuid = w.committed().superblock().uuid;
    assert_ne!(new_uuid, old_uuid);
    let disk = w.committed().device();
    let limits = Limits {
        max_choices: 64,
        torn: true,
        seed: 2,
    };
    let root = ardoise_core::Dir::new();
    let fresh = Fresh {
        root: &root,
        uuid: [3; 16],
        time: 1,
    };
    // Vus : ancien, vierge, neuf en clair, neuf chiffré.
    let mut seen = [0u32; 4];
    for cut in 0..disk.cuts() {
        disk.cut_states(cut, limits).visit(|_, image| {
            let content = examine(image).unwrap_or_else(|e| panic!("coupure {cut} : {e:?}"));
            assert!(
                matches!(
                    content,
                    Content::Ardoise | Content::Blank | Content::Unfinished
                ),
                "coupure {cut} : {content:?}"
            );
            let opts = WriteOptions {
                allow_volatile: true,
                ..WriteOptions::default()
            };
            let (w, origin) = claim(image.clone(), &fresh, opts)
                .unwrap_or_else(|e| panic!("coupure {cut} : {e:?}"));
            let mut fs = Filesystem::mount(w.into_device()).unwrap();
            assert!(
                check(&fs, &CheckLimits::default()).errors.is_empty(),
                "coupure {cut}"
            );
            let uuid = fs.superblock().uuid;
            if origin == Origin::Formatted {
                seen[1] += 1;
                assert_eq!(fs.key_state().unwrap(), KeyState::Clear);
            } else if uuid == old_uuid {
                seen[0] += 1;
                assert_eq!(fs.key_state().unwrap(), KeyState::Clear);
                assert_eq!(read(&fs, b"clair").unwrap(), b"lisible", "coupure {cut}");
            } else {
                assert_eq!(uuid, new_uuid, "coupure {cut}");
                assert_eq!(read(&fs, b"clair"), Err(Error::NotFound), "coupure {cut}");
                if fs.key_state().unwrap() == KeyState::Clear {
                    seen[2] += 1;
                } else {
                    seen[3] += 1;
                    assert_eq!(fs.key_state().unwrap(), KeyState::Locked);
                    fs.unlock(Secret::Recovery(&recovery)).unwrap();
                }
            }
        });
    }
    assert!(seen.iter().all(|&n| n > 0), "{seen:?}");
    // La phrase ouvre le volume final.
    let mut fs = Filesystem::mount(disk.current()).unwrap();
    fs.unlock(Secret::Passphrase(PHRASE)).unwrap();
}
