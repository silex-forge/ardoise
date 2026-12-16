//! Service de fichiers d'Ardoise, processus isolé sur Basalte.
//!
//! Le manifeste ne lui donne que son point de réception :
//!
//! ```text
//! caps = [receive]
//! ```
//!
//! Toute la logique est ailleurs : `ardoise-core` (le système de
//! fichiers), `ardoise-serve` (le protocole, les droits, les poignées).
//! Ce fichier fabrique le volume et fait les appels au noyau : recevoir
//! une demande, la faire servir, répondre aussitôt.
//!
//! **Par défaut, le volume est en mémoire** : formaté à chaque démarrage
//! du service avec quelques fichiers d'accueil, il ne survit ni à l'arrêt
//! de la machine ni à la mort du service. Le service le dit au journal.
//!
//! **Construit avec `partition`**, le volume est sur la partition d'essai
//! `silex-essai`, que le relais d'écriture de Quartz lui sert, et rien
//! d'autre (`caps = [receive, endpoint:partition, log]`) : monté s'il y est,
//! formaté si elle est vierge, refusé sinon sans une écriture (module
//! `partition`). Ce qu'un client valide survit à l'arrêt.
//!
//! Tout appelant que le manifeste autorise reçoit le dossier `home` du
//! volume, en écriture ; le dossier `system` n'est donné à personne. Un
//! client peut en dériver une poignée bornée à l'un de ses dossiers, en
//! lecture seule s'il le veut, et la transmettre (`ardoise_boucle::
//! serve_derivable`, un second fil relaie le point de réception
//! d'`init`).
#![no_std]
#![no_main]

extern crate alloc;

#[cfg(not(feature = "partition"))]
mod memory;
#[cfg(feature = "partition")]
mod partition;

use ardoise_boucle::serve_derivable;
#[cfg(feature = "partition")]
use ardoise_core::WriteOptions;
use ardoise_rt::{Buffer, EXIT_KERNEL, Line, say};
#[cfg(feature = "partition")]
use ardoise_serve::{ArdoiseVolume, Server};
use basalte_sys::heap::{ProcessHeap, heap_words};
use basalte_sys::{clock_now, process_exit};

/// Borne du tas : le volume, ses modifications en attente, les tables.
const HEAP_BYTES: usize = 20 << 20;

#[global_allocator]
static HEAP: ProcessHeap<{ heap_words(HEAP_BYTES) }> = ProcessHeap::new();

/// Poignée de départ : le point de réception.
const ENDPOINT: u64 = 2;

/// Mémoire des modifications en attente, au plus.
const PENDING_BYTES: u64 = 4 << 20;

/// Code de sortie : volume impossible à fabriquer.
const EXIT_VOLUME: u64 = 2;

fn fail(why: &[u8], code: u64) -> ! {
    Line::new().text(b"ardoised: FAILED ").text(why).say();
    process_exit(code)
}

#[cfg(feature = "essai-mort")]
mod death {
    //! Pour le scénario de relance : le service meurt une fois, à la
    //! première demande de métadonnées du chemin `essai-mort`.

    /// Marque lue par les contrôles d'une archive : ce binaire meurt sur
    /// commande, il n'est pas à livrer.
    #[used]
    static TEST_BUILD: [u8; 39] = *b"ARDOISE-TEST-BUILD: ardoised essai-mort";

    pub fn check(words: [u64; 4], data: &[u8], restarts: u64) {
        if restarts == 0 && words == [7, 0, 0, 0] && data == b"essai-mort" {
            super::fail(b"killed by the scenario", 7);
        }
    }
}

// Le point d'entrée que `basalte-sys` appelle doit garder son nom, et le
// tampon de messages se prend au mot de départ : ce sont les deux seuls
// `unsafe` du service.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de départ donné par `init` à ce fil, le
    // fil initial ; aucun autre `Buffer` n'est construit.
    let Some(buffer) = (unsafe { Buffer::new(word) }) else {
        fail(b"no message buffer", EXIT_KERNEL)
    };
    #[cfg(feature = "essai-mort")]
    let restarts = basalte_manifest::StartWord::decode(word).restarts;

    let Ok(now) = clock_now(0) else {
        fail(b"clock", EXIT_KERNEL)
    };
    let buffer = core::cell::RefCell::new(buffer);
    #[cfg(not(feature = "partition"))]
    let mut server = {
        let server = memory::volume(now);
        Line::new()
            .text(b"ardoised: memory volume of ")
            .decimal(memory::VOLUME_BLOCKS.saturating_mul(4))
            .text(b" KiB formatted, nothing survives a restart")
            .say();
        server
    };
    #[cfg(feature = "partition")]
    let mut server = {
        let options = WriteOptions {
            allow_volatile: false,
            max_pending: PENDING_BYTES,
        };
        let mut server = Server::new(ArdoiseVolume::new(partition::volume(&buffer, now, options)));
        if server.grant_others(b"home", true).is_err() {
            fail(b"home not granted", EXIT_VOLUME);
        }
        server
    };
    say(b"ardoised: serving home\n");

    #[cfg(feature = "essai-mort")]
    let spy = |words: [u64; 4], data: &[u8]| death::check(words, data, restarts);
    #[cfg(not(feature = "essai-mort"))]
    let spy = |_: [u64; 4], _: &[u8]| {};
    serve_derivable(b"ardoised", ENDPOINT, &buffer, &mut server, spy)
}
