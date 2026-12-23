//! Relecture de Silex 0.45.0, M1, point 4 : la mémoire d'Argon2id
//! (64 Mio) refusée côté serveur. Onyx la demande par `try_reserve_exact`
//! et rend une erreur ; le cœur la dit `MemoryLimit`, le service `Limit`.
//! Ici, un allocateur global qui refuse tout bloc d'au moins 32 Mio quand
//! `REFUSE` est levé : chaque demande à secret est refusée proprement,
//! l'état des clés ne change pas, rien n'est écrit à moitié, et la même
//! demande réussit dès que la mémoire revient.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]
#![allow(unsafe_code)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use ardoise_core::{
    BuildOptions, EntropySource, FsWriter, MemDevice, RandomError, WriteOptions, build,
};
use ardoise_proto::{KeyState, Status};
use ardoise_serve::{ArdoiseVolume, Server, parse_table};
use common::*;

/// Refuse les grands blocs quand levé.
static REFUSE: AtomicBool = AtomicBool::new(false);

struct Scarce;

// SAFETY : délègue à `System`, ou rend un pointeur nul (refus permis par
// `GlobalAlloc::alloc`).
unsafe impl GlobalAlloc for Scarce {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.load(Ordering::SeqCst) && layout.size() >= 32 << 20 {
            return std::ptr::null_mut();
        }
        // SAFETY : mêmes exigences que l'appel reçu.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY : `ptr` vient de `System.alloc` avec ce `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Scarce = Scarce;

const TABLE: &[u8] = b"9:bureau:partage+cles:1M/64";
const BUREAU: u64 = 9;
const PHRASE: &[u8] = b"phrase d'essai de la memoire";
const OTHER: &[u8] = b"autre phrase d'essai";

struct Fixed(u64);

impl EntropySource for Fixed {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        for b in out.iter_mut() {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            *b = (self.0 >> 56) as u8;
        }
        Ok(())
    }
}

fn admit(server: &Shared) {
    let table = parse_table(TABLE).unwrap();
    let mut s = server.borrow_mut();
    for admission in &table {
        s.admit(admission, 5).unwrap();
    }
    for accounted in s.account(&table, 5) {
        accounted.result.unwrap();
    }
    s.commit().unwrap();
}

fn served() -> Shared {
    let mut device = MemDevice::new(2048);
    let opts = BuildOptions {
        total_blocks: 2048,
        uuid: [4; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &tree(&[("home/garde.txt", b"garde")]), &opts).unwrap();
    let mut w = FsWriter::mount(device, WriteOptions::default()).unwrap();
    w.set_entropy(Box::new(Fixed(7))).unwrap();
    let server = Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(w))));
    admit(&server);
    server
}

fn refused<T: std::fmt::Debug>(r: Result<T, ardoise_proto::Error<()>>) {
    assert_eq!(r.unwrap_err(), ardoise_proto::Error::Refused(Status::Limit));
}

fn state(server: &Shared) -> KeyState {
    client(server, BUREAU).key_state().unwrap()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Argon2id de 64 Mio : hors de portée de Miri (Onyx le vérifie sous Miri)"
)]
fn argon2id_without_memory_is_refused_cleanly() {
    let server = served();
    // Activer : refusé avant toute écriture (tout est tiré, Argon2id
    // compris, avant de reformater) ; le volume en clair reste servi.
    REFUSE.store(true, Ordering::SeqCst);
    refused(client(&server, BUREAU).activate(PHRASE));
    REFUSE.store(false, Ordering::SeqCst);
    assert_eq!(state(&server), KeyState::Clear);
    assert!(!server.borrow_mut().take_reformatted());
    assert_eq!(
        content(&mut client(&server, BUREAU), b"garde.txt"),
        b"garde"
    );
    // La même demande, la mémoire revenue.
    client(&server, BUREAU).activate(PHRASE).unwrap();
    assert!(server.borrow_mut().take_reformatted());
    admit(&server);
    // Changer la phrase : refusé, l'ancienne phrase ouvre toujours.
    REFUSE.store(true, Ordering::SeqCst);
    refused(client(&server, BUREAU).change_passphrase(PHRASE, OTHER));
    refused(client(&server, BUREAU).rotate(PHRASE, OTHER));
    REFUSE.store(false, Ordering::SeqCst);
    client(&server, BUREAU).lock().unwrap();
    assert_eq!(state(&server), KeyState::Locked);
    // Déverrouiller : refusé, toujours verrouillé ; puis ouvert.
    REFUSE.store(true, Ordering::SeqCst);
    refused(client(&server, BUREAU).unlock(false, PHRASE));
    REFUSE.store(false, Ordering::SeqCst);
    assert_eq!(state(&server), KeyState::Locked);
    // L'ancienne phrase ouvre : ni le changement ni la rotation n'ont
    // rien laissé d'écrit.
    client(&server, BUREAU).unlock(false, PHRASE).unwrap();
    assert_eq!(state(&server), KeyState::Unlocked);
}
