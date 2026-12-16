//! `ext4d` : un volume ext4 servi en lecture seule, processus isolé sur
//! Basalte, par le même protocole `SFS1` qu'`ardoised`.
//!
//! **Lecture seule, par construction** : le service ne tient qu'un
//! périphérique sans écriture (`BlockDevice`), ne rejoue aucun journal, et
//! répond `ReadOnly` à toute modification.
//!
//! **Le disque est celui que sert Quartz** (`endpoint:disk`, le relais de
//! lecture seule du protocole des blocs) : ce service lui confie une
//! mémoire de 64 Kio, cherche dans la table GPT la partition « système de
//! fichiers Linux » et la monte. Il n'émet que décrire, confier la fenêtre
//! et lire (`ardoise-blocs` ne sait rien d'autre). Deux partitions Linux :
//! aucune n'est choisie, le service refuse.
#![no_std]
#![no_main]

mod disque;

use core::cell::RefCell;

use ardoise_blocs::{OpenError, ReadDisk};
use ardoise_boucle::serve;
use ardoise_disk::{Area, DiskError, linux_area};
use ardoise_ext4::{Error, Ext4};
use ardoise_gpt::GptError;
use ardoise_rt::{Buffer, EXIT_DEFINITIVE, EXIT_KERNEL, Line, fail, say};
use ardoise_serve::{Ext4Volume, Server};
use basalte_sys::heap::{ProcessHeap, heap_words};
use quartz_wire::block::{self, Link};

use crate::disque::{DiskLink, Memory};

/// Tas : les tampons d'un bloc et les noms d'une demande.
const HEAP_BYTES: usize = 2 << 20;

#[global_allocator]
static HEAP: ProcessHeap<{ heap_words(HEAP_BYTES) }> = ProcessHeap::new();

/// Poignée du point de réception (première de `caps`).
const ENDPOINT: u64 = 2;
/// Poignée d'appel vers le service de blocs (deuxième de `caps`).
const DISK: u64 = 3;

/// La fenêtre confiée au service de blocs : 64 Kio, projetés loin des
/// images, des piles et du tas.
const WINDOW_PAGES: u64 = 16;
const WINDOW_VA: u64 = 345 << 30;

/// Code de sortie : le service de blocs ne répond pas, ou pas encore. Le
/// superviseur relance.
const EXIT_DISK: u64 = 5;

/// Le volume servi : ext4, sur une partition, sur le disque de Quartz.
type Volume<'a> = Ext4<Area<ReadDisk<DiskLink<'a>, Memory>>>;

/// Pas de volume à servir. C'est définitif : relancé, le service lirait le
/// même disque et le refuserait de même ; son superviseur ne le relance
/// pas.
fn refuse(why: &[u8]) -> ! {
    fail(b"ext4d", why, EXIT_DEFINITIVE)
}

/// Finit le service une fois la fenêtre confiée : elle est d'abord reprise
/// au service de blocs, qui libère ainsi sa place (il en a quatre et ne
/// sait pas qu'un client est mort). Depuis Basalte 0.11.0, `init` apprend
/// la fin d'un processus même quand le relais tient encore sa fenêtre :
/// une fin non choisie (panique, faute) ne la reprend pas et le service est
/// relancé quand même (scénario `disque-panique`) ; le relancé reprend la
/// même place, celle de son point d'appel.
fn leave(buffer: &RefCell<Buffer>, why: &[u8], code: u64) -> ! {
    let mut link = DiskLink {
        endpoint: DISK,
        buffer,
    };
    let _ = link.call(block::LABEL, [block::OP_DETACH, 0, 0, 0], None);
    fail(b"ext4d", why, code)
}

/// Le disque ne répond pas comme il faut. Ce n'est pas définitif : le
/// pilote peut être en train de revenir.
fn unavailable(why: &[u8]) -> ! {
    fail(b"ext4d", why, EXIT_DISK)
}

/// Ouvre le disque de Quartz et y monte la partition « système de fichiers
/// Linux ».
fn mount(buffer: &RefCell<Buffer>) -> Volume<'_> {
    let Ok(window) = Memory::new(WINDOW_PAGES, WINDOW_VA) else {
        fail(b"ext4d", b"no memory for the disk window", EXIT_KERNEL)
    };
    let link = DiskLink {
        endpoint: DISK,
        buffer,
    };
    let leave = |why: &[u8], code: u64| -> ! { leave(buffer, why, code) };
    let disk = match ReadDisk::open(link, window) {
        Ok(disk) => disk,
        Err(OpenError::Describe(block::Error::Refused(block::STATUS_DEVICE))) => {
            unavailable(b"no disk")
        }
        Err(OpenError::Describe(_)) => unavailable(b"disk not described"),
        Err(OpenError::Attach(_)) => unavailable(b"disk window refused"),
        Err(OpenError::Window) => refuse(b"disk sectors larger than the window"),
    };
    #[cfg(feature = "essai-mort")]
    death::last_sector(&disk);
    let area = match linux_area(disk, None) {
        Ok(area) => area,
        Err(DiskError::Table(GptError::Io)) => leave(b"disk not read", EXIT_DISK),
        Err(DiskError::Table(_) | DiskError::Geometry) => {
            leave(b"no partition table", EXIT_DEFINITIVE)
        }
        Err(DiskError::SectorSize) => leave(b"sector size not supported", EXIT_DEFINITIVE),
        Err(DiskError::Ambiguous) => {
            leave(b"several Linux partitions, none chosen", EXIT_DEFINITIVE)
        }
        Err(_) => leave(b"no Linux partition", EXIT_DEFINITIVE),
    };
    let bytes = area.bytes();
    match Ext4::mount(area, 0, bytes) {
        Ok(fs) => {
            Line::new()
                .text(b"ext4d: ext4 volume of ")
                .decimal(bytes / 1024)
                .text(b" KiB, blocks of ")
                .decimal(fs.block_size())
                .text(if fs.checksums() {
                    b", checksums verified".as_slice()
                } else {
                    b", no checksums".as_slice()
                })
                .say();
            fs
        }
        Err(Error::NeedsRecovery) => {
            leave(b"journal needs recovery, volume refused", EXIT_DEFINITIVE)
        }
        Err(Error::Unsupported(_)) => {
            leave(b"unsupported feature, volume refused", EXIT_DEFINITIVE)
        }
        Err(Error::NotExt4) => leave(b"not an ext4 volume", EXIT_DEFINITIVE),
        Err(_) => leave(b"volume corrupted", EXIT_DEFINITIVE),
    }
}

#[cfg(feature = "essai-mort")]
mod death {
    //! Pour le scénario où le pilote du disque meurt : une lecture du
    //! dernier secteur, celle sur laquelle le pilote d'essai de Quartz
    //! meurt une fois. Elle doit aboutir quand même.

    use ardoise_disk::Sectors;

    /// Marque lue dans l'image de démarrage : cette construction n'est pas
    /// livrable.
    #[used]
    static TEST_BUILD: [u8; 36] = *b"ARDOISE-TEST-BUILD: ext4d essai-mort";

    pub fn last_sector<S: Sectors>(disk: &S) {
        let mut sector = [0u8; 4096];
        let size = usize::try_from(disk.sector_bytes()).unwrap_or(usize::MAX);
        let read = sector
            .get_mut(..size)
            .zip(disk.sectors().checked_sub(1))
            .is_some_and(|(buf, last)| disk.read(last, buf).is_ok());
        if !read {
            super::unavailable(b"last sector not read");
        }
        super::say(b"ext4d: last sector read, the scenario's driver death survived\n");
    }
}

#[cfg(feature = "essai-panique")]
mod panic_once {
    //! Pour le scénario où le service meurt sans l'avoir choisi : dans sa
    //! première vie, une fois le volume monté (la fenêtre tenue par le
    //! relais), il panique. Relancé, il sert.

    /// Marque lue dans l'image de démarrage : cette construction n'est pas
    /// livrable.
    #[used]
    static TEST_BUILD: [u8; 39] = *b"ARDOISE-TEST-BUILD: ext4d essai-panique";

    #[allow(clippy::panic)]
    pub fn first_life(word: u64) {
        if basalte_manifest::StartWord::decode(word).restarts == 0 {
            super::say(b"ext4d: dying on purpose, window held by the relay\n");
            panic!("scénario disque-panique");
        }
    }
}

/// Point d'entrée : le mot de démarrage du noyau.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de démarrage que le noyau donne à ce
    // processus ; le tampon de messages qu'il désigne est projeté pour
    // toute la vie du fil et n'est tenu que par cette valeur.
    let Some(buffer) = (unsafe { Buffer::new(word) }) else {
        fail(b"ext4d", b"no message buffer", EXIT_KERNEL)
    };
    let buffer = RefCell::new(buffer);
    let volume = mount(&buffer);
    #[cfg(feature = "essai-panique")]
    panic_once::first_life(word);
    let mut server = Server::new(Ext4Volume::new(volume));
    // Tout le volume, sans écriture, à qui tient le droit d'appeler : le
    // manifeste décide de qui c'est.
    if server.grant_others(b"", false).is_err() {
        leave(&buffer, b"root not granted", EXIT_DEFINITIVE);
    }
    say(b"ext4d: serving, read-only\n");
    serve(b"ext4d", ENDPOINT, &buffer, &mut server, |_, _| {})
}
