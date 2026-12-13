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
//! **Le volume est en mémoire** tant qu'aucun pilote de disque n'existe :
//! formaté à chaque démarrage du service avec quelques fichiers d'accueil,
//! il ne survit ni à l'arrêt de la machine ni à la mort du service. Le
//! service le dit au journal. Tout appelant que le manifeste autorise
//! reçoit le dossier `home` du volume, en écriture ; le dossier `system`
//! n'est donné à personne.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, BuildOptions, Dir, Entry, FsWriter, IoError, MemDevice,
    WriteOptions, build,
};
use ardoise_format::Block;
use ardoise_proto::{DATA_MAX, LABEL, Status};
use ardoise_rt::{Buffer, Line, data_len, handles, protocol, say};
use ardoise_serve::{ArdoiseVolume, Server};
use basalte_sys::heap::{ProcessHeap, heap_words};
use basalte_sys::{INFO_NOTIFICATION, clock_now, message_info, process_exit, receive, reply};

/// Borne du tas : le volume, ses modifications en attente, les tables.
const HEAP_BYTES: usize = 20 << 20;

#[global_allocator]
static HEAP: ProcessHeap<{ heap_words(HEAP_BYTES) }> = ProcessHeap::new();

/// Poignée de départ : le point de réception.
const ENDPOINT: u64 = 2;

/// Taille du volume en mémoire : 2 048 blocs, 8 Mio.
const VOLUME_BLOCKS: u64 = 2048;
/// Mémoire des modifications en attente, au plus.
const PENDING_BYTES: u64 = 4 << 20;

/// Code de sortie : volume impossible à fabriquer.
const EXIT_VOLUME: u64 = 2;
/// Code de sortie : appel au noyau refusé. Ce n'est pas le code définitif
/// de Basalte (3) : le superviseur relance.
const EXIT_KERNEL: u64 = 4;

/// Le volume en mémoire. Il dit la vérité sur lui-même : rien de ce qu'il
/// reçoit n'est durable.
struct RamDisk(MemDevice);

impl BlockDevice for RamDisk {
    fn block_count(&self) -> u64 {
        self.0.block_count()
    }

    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        self.0.read_block(index, buf)
    }
}

impl BlockDeviceMut for RamDisk {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        self.0.write_block(index, data)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.0.flush()
    }

    fn durable(&self) -> bool {
        false
    }
}

fn fail(why: &[u8], code: u64) -> ! {
    Line::new().text(b"ardoised: FAILED ").text(why).say();
    process_exit(code)
}

const WELCOME: &[u8] = b"Bienvenue dans Silex.\n\
\n\
Ces fichiers sont servis par Ardoise, le syst\xC3\xA8me de fichiers de Silex.\n\
Le volume est en m\xC3\xA9moire : ce que vous \xC3\xA9crivez ici dispara\xC3\xAEt \xC3\xA0 l'arr\xC3\xAAt.\n";

const ABOUT: &[u8] =
    b"Ardoise range tout en copie sur \xC3\xA9criture : chaque bloc porte sa somme,\n\
un volume est toujours dans une g\xC3\xA9n\xC3\xA9ration valid\xC3\xA9e.\n";

fn directory(entries: Vec<(&[u8], Entry)>) -> Dir {
    Dir {
        entries: entries
            .into_iter()
            .map(|(name, entry)| (name.to_vec(), entry))
            .collect::<BTreeMap<_, _>>(),
    }
}

/// L'arbre d'accueil : `home` pour les clients, `system` pour personne.
fn welcome() -> Dir {
    let documents = directory(alloc::vec![(
        b"Ardoise.txt".as_slice(),
        Entry::File(ABOUT.to_vec())
    )]);
    let home = directory(alloc::vec![
        (b"Bienvenue.txt".as_slice(), Entry::File(WELCOME.to_vec())),
        (b"Documents".as_slice(), Entry::Dir(documents)),
        (b"Images".as_slice(), Entry::Dir(Dir::new())),
    ]);
    let system = directory(alloc::vec![(
        b"version".as_slice(),
        Entry::File(env!("CARGO_PKG_VERSION").as_bytes().to_vec())
    )]);
    directory(alloc::vec![
        (b"home".as_slice(), Entry::Dir(home)),
        (b"system".as_slice(), Entry::Dir(system)),
    ])
}

/// Formate le volume en mémoire, le monte, et y donne `home` à tous.
fn volume(now: u64) -> Server<ArdoiseVolume<RamDisk>> {
    let mut disk = RamDisk(MemDevice::new(VOLUME_BLOCKS));
    let options = BuildOptions {
        total_blocks: VOLUME_BLOCKS,
        // Un volume d'un démarrage : identifiant fixe, daté de l'horloge.
        uuid: *b"ardoised-memoire",
        time: now,
        reserved_blocks: None,
    };
    if build(&mut disk, &welcome(), &options).is_err() {
        fail(b"volume not built", EXIT_VOLUME);
    }
    let options = WriteOptions {
        // Décision explicite : ce volume n'est pas durable, et c'est dit.
        allow_volatile: true,
        max_pending: PENDING_BYTES,
    };
    let Ok(writer) = FsWriter::mount(disk, options) else {
        fail(b"volume not mounted", EXIT_VOLUME)
    };
    let mut server = Server::new(ArdoiseVolume::new(writer));
    if server.grant_others(b"home", true).is_err() {
        fail(b"home not granted", EXIT_VOLUME);
    }
    server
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
    let Some(mut buffer) = (unsafe { Buffer::new(word) }) else {
        fail(b"no message buffer", EXIT_KERNEL)
    };
    #[cfg(feature = "essai-mort")]
    let restarts = basalte_manifest::StartWord::decode(word).restarts;

    let Ok(now) = clock_now(0) else {
        fail(b"clock", EXIT_KERNEL)
    };
    let mut server = volume(now);
    Line::new()
        .text(b"ardoised: memory volume of ")
        .decimal(VOLUME_BLOCKS.saturating_mul(4))
        .text(b" KiB formatted, nothing survives a restart")
        .say();
    say(b"ardoised: serving home\n");

    let mut data = [0u8; DATA_MAX];
    let mut out = [0u8; DATA_MAX];
    loop {
        let message = match receive(ENDPOINT, u64::MAX) {
            Ok(message) if message.info & INFO_NOTIFICATION != 0 => continue,
            Ok(message) => message,
            Err(_) => fail(b"receive", EXIT_KERNEL),
        };
        let len = data_len(message.info);
        let Some(bytes) = data.get_mut(..len) else {
            continue;
        };
        buffer.take(bytes);
        #[cfg(feature = "essai-mort")]
        death::check(message.words, bytes, restarts);
        // Un autre protocole, ou une poignée jointe : ce n'est pas une
        // demande de fichiers.
        let (words, len) = if protocol(message.info) != LABEL || handles(message.info) != 0 {
            ([Status::BadRequest.code(), 0, 0, 0], 0)
        } else {
            // L'heure d'une modification : l'horloge monotone du noyau.
            let now = clock_now(0).unwrap_or(now);
            server.serve(message.label, message.words, bytes, now, &mut out)
        };
        buffer.put(out.get(..len).unwrap_or(&[]));
        let len = u64::try_from(len).unwrap_or(0);
        // Un appelant mort entre-temps n'attend plus de réponse.
        let _ = reply(message_info(len, 0, LABEL, false), words);
    }
}
