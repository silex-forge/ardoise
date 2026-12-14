//! `ext4d` : un volume ext4 servi en lecture seule, processus isolé sur
//! Basalte, par le même protocole `SFS1` qu'`ardoised`.
//!
//! **Lecture seule, par construction** : le service ne tient qu'un
//! périphérique sans écriture (`BlockDevice`), ne rejoue aucun journal, et
//! répond `ReadOnly` à toute modification.
//!
//! **Le disque est embarqué** : le protocole de blocs de Quartz n'existe
//! pas encore. Ce binaire porte un disque d'essai (table GPT, une
//! partition ext4 faite par `mke2fs`) : il prouve la chaîne — table de
//! partitions, montage, protocole, isolement — pas la lecture d'un disque
//! réel. Seul `Disk` changera le jour où une capacité de blocs en lecture
//! existera.
#![no_std]
#![no_main]

use ardoise_boucle::serve;
use ardoise_core::{BlockDevice, IoError};
use ardoise_ext4::{Error, Ext4};
use ardoise_format::Block;
use ardoise_gpt::LINUX_FILESYSTEM;
use ardoise_rt::{Buffer, EXIT_DEFINITIVE, EXIT_KERNEL, Line, fail, say};
use ardoise_serve::{Ext4Volume, Server};
use basalte_sys::heap::{ProcessHeap, heap_words};

/// Tas : les tampons d'un bloc et les noms d'une demande.
const HEAP_BYTES: usize = 2 << 20;

#[global_allocator]
static HEAP: ProcessHeap<{ heap_words(HEAP_BYTES) }> = ProcessHeap::new();

/// Poignée du point de réception (première de `caps`).
const ENDPOINT: u64 = 2;

/// Repère lisible dans le binaire : ce service porte un disque d'essai.
#[used]
static TEST_BUILD: [u8; 40] = *b"ARDOISE-TEST-BUILD: ext4d embedded disk\n";

/// Le disque d'essai, fait par `scripts/images-ext4.sh`.
#[cfg(not(feature = "essai-journal"))]
static DISK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/ext4-images/disque/disque.img"
));

/// Le même disque, volume pas démonté proprement : le scénario
/// `ext4-journal` constate qu'il est refusé.
#[cfg(feature = "essai-journal")]
static DISK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/ext4-images/disque/disque-journal.img"
));

/// Un disque en lecture seule : des octets que rien ne peut écrire.
struct Disk(&'static [u8]);

impl BlockDevice for Disk {
    fn block_count(&self) -> u64 {
        u64::try_from(self.0.len() / 4096).unwrap_or(0)
    }

    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        let block = usize::try_from(index)
            .ok()
            .and_then(|index| index.checked_mul(4096))
            .and_then(|at| self.0.get(at..at.checked_add(4096)?))
            .ok_or(IoError)?;
        buf.copy_from_slice(block);
        Ok(())
    }
}

/// Pas de volume à servir. C'est définitif : relancé, le service lirait le
/// même disque et le refuserait de même ; son superviseur ne le relance
/// pas.
fn refuse(why: &[u8]) -> ! {
    fail(b"ext4d", why, EXIT_DEFINITIVE)
}

/// Monte la première partition « système de fichiers Linux » du disque.
fn mount() -> Ext4<Disk> {
    let Ok(partitions) = ardoise_gpt::read(&Disk(DISK)) else {
        refuse(b"no partition table")
    };
    let Some(partition) = partitions.iter().find(|p| p.type_guid == LINUX_FILESYSTEM) else {
        refuse(b"no Linux partition")
    };
    match Ext4::mount(Disk(DISK), partition.first_byte, partition.bytes) {
        Ok(fs) => {
            Line::new()
                .text(b"ext4d: partition ")
                .decimal(u64::from(partition.index).saturating_add(1))
                .text(b", ext4 volume of ")
                .decimal(partition.bytes / 1024)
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
        Err(Error::NeedsRecovery) => refuse(b"journal needs recovery, volume refused"),
        Err(Error::Unsupported(_)) => refuse(b"unsupported feature, volume refused"),
        Err(Error::NotExt4) => refuse(b"not an ext4 volume"),
        Err(_) => refuse(b"volume corrupted"),
    }
}

/// Point d'entrée : le mot de démarrage du noyau.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de démarrage que le noyau donne à ce
    // processus ; le tampon de messages qu'il désigne est projeté pour
    // toute la vie du fil et n'est tenu que par cette valeur.
    let Some(mut buffer) = (unsafe { Buffer::new(word) }) else {
        fail(b"ext4d", b"no message buffer", EXIT_KERNEL)
    };
    let mut server = Server::new(Ext4Volume::new(mount()));
    // Tout le volume, sans écriture, à qui tient le droit d'appeler : le
    // manifeste décide de qui c'est.
    if server.grant_others(b"", false).is_err() {
        refuse(b"root not granted");
    }
    say(b"ext4d: serving, read-only\n");
    serve(b"ext4d", ENDPOINT, &mut buffer, &mut server, |_, _| {})
}
