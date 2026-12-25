//! Le volume d'`ardoised` sur la partition d'essai de Silex
//! (`silex-essai`), servie par le relais d'écriture de Quartz
//! (`quartz-partd`) : le disque que ce relais décrit **est** la partition,
//! en blocs relatifs, et il refuse tout ce qui en sort. `ardoised` ne
//! reçoit que ce point d'appel (`endpoint:partition`), jamais celui du
//! pilote (`endpoint:nvme`).
//!
//! La décision est celle d'`ardoise_disk::claim` : un volume Ardoise qui se
//! monte est monté ; une partition vierge (aucune signature reconnue) est
//! formatée puis montée ; tout le reste est refusé **sans une écriture** —
//! la signature d'un autre, un volume Ardoise abîmé (jamais reformaté).
//! Avant tout refus, la fenêtre est reprise au relais.

use core::cell::RefCell;

use ardoise_blocs::{OpenError, WriteDisk};
use ardoise_core::{Dir, Entry, FsWriter, Old, WriteOptions};
use ardoise_disk::{ArdoisePartition, ClaimError, DiskError, Fresh, Origin, claim, granted};
use ardoise_disque::{DiskLink, Memory};
use ardoise_rt::{Buffer, EXIT_DEFINITIVE, EXIT_KERNEL, Line, fail, say};
use quartz_wire::block::{self, Link};

/// Poignée du point d'appel du relais (`endpoint:partition`, la première
/// capacité du manifeste après le point de réception).
const PARTITION: u64 = 3;

/// La fenêtre confiée au relais : 64 Kio, seize blocs par transfert.
const WINDOW_PAGES: u64 = 16;
/// Son adresse, loin du tas et de la pile.
const WINDOW_VA: u64 = 346 << 30;

/// Code de sortie : partition indisponible pour l'instant (relance utile).
const EXIT_DISK: u64 = 5;

/// Le volume sur la partition.
pub type Volume<'a> = FsWriter<ArdoisePartition<WriteDisk<DiskLink<'a>, Memory>>>;

/// Reprend la fenêtre au relais, puis s'arrête : un refus n'y laisse rien.
fn leave(buffer: &RefCell<Buffer>, why: &[u8], code: u64) -> ! {
    let mut link = DiskLink {
        endpoint: PARTITION,
        buffer,
    };
    let _ = link.call(block::LABEL, [block::OP_DETACH, 0, 0, 0], None);
    fail(b"ardoised", why, code)
}

const WELCOME: &[u8] = b"Bienvenue dans Silex.\n\
\n\
Ces fichiers sont servis par Ardoise, le syst\xC3\xA8me de fichiers de Silex,\n\
sur la partition d'essai silex-essai : ils survivent \xC3\xA0 l'arr\xC3\xAAt.\n";

/// L'arbre d'une partition vierge : `home` pour les clients, `system` pour
/// personne.
fn welcome() -> Dir {
    let mut home = Dir::new();
    home.entries
        .insert(b"Bienvenue.txt".to_vec(), Entry::File(WELCOME.to_vec()));
    home.entries
        .insert(b"Documents".to_vec(), Entry::Dir(Dir::new()));
    let mut root = system();
    root.entries.insert(b"home".to_vec(), Entry::Dir(home));
    root
}

/// Ce que tout volume d'`ardoised` porte en clair à sa racine : `system`
/// et sa version. Une partition vierge le reçoit avec `home`
/// ([`welcome`]) ; un volume reformaté chiffré, seul, dès sa construction
/// (0.21.3 : `home` y est fait chiffré par l'admission).
pub fn system() -> Dir {
    let mut system = Dir::new();
    system.entries.insert(
        b"version".to_vec(),
        Entry::File(env!("CARGO_PKG_VERSION").as_bytes().to_vec()),
    );
    let mut root = Dir::new();
    root.entries.insert(b"system".to_vec(), Entry::Dir(system));
    root
}

/// Ouvre la partition et la prend : montée, formatée ou refusée.
pub fn volume(buffer: &RefCell<Buffer>, now: u64, options: WriteOptions) -> Volume<'_> {
    let Ok(window) = Memory::new(WINDOW_PAGES, WINDOW_VA) else {
        fail(
            b"ardoised",
            b"no memory for the partition window",
            EXIT_KERNEL,
        )
    };
    let link = DiskLink {
        endpoint: PARTITION,
        buffer,
    };
    let leave = |why: &[u8], code: u64| -> ! { leave(buffer, why, code) };
    let disk = match WriteDisk::open(link, window) {
        Ok(disk) => disk,
        // Le relais n'a rien accordé : pas de partition d'essai dans la
        // table (ou d'un autre type). Relancé, il ne trouverait pas mieux.
        Err(OpenError::Describe(block::Error::Refused(block::STATUS_DEVICE))) => fail(
            b"ardoised",
            b"no partition granted, nothing written",
            EXIT_DEFINITIVE,
        ),
        Err(OpenError::Describe(_)) => fail(b"ardoised", b"partition not described", EXIT_DISK),
        Err(OpenError::Attach(_)) => fail(b"ardoised", b"partition window refused", EXIT_DISK),
        Err(OpenError::Window) => fail(
            b"ardoised",
            b"partition sectors larger than the window",
            EXIT_DEFINITIVE,
        ),
    };
    let partition = match granted(disk) {
        Ok(partition) => partition,
        Err(DiskError::ReadOnly) => leave(b"partition read-only, nothing written", EXIT_DEFINITIVE),
        Err(_) => leave(b"partition geometry refused", EXIT_DEFINITIVE),
    };
    let blocks = ardoise_core::BlockDevice::block_count(&partition);
    Line::new()
        .text(b"ardoised: partition of ")
        .decimal(blocks.saturating_mul(4))
        .text(b" KiB granted for writing")
        .say();
    let root = welcome();
    let mut uuid = *b"silex-essai-0000";
    if let Some(tail) = uuid.get_mut(8..) {
        tail.copy_from_slice(&now.to_le_bytes());
    }
    let fresh = Fresh {
        root: &root,
        uuid,
        time: now,
    };
    let (writer, origin) = match claim(partition, &fresh, options) {
        Ok(taken) => taken,
        Err(ClaimError::Foreign(name)) => {
            Line::new()
                .text(b"ardoised: partition holds ")
                .text(name.as_bytes())
                .say();
            leave(
                b"foreign partition refused, nothing written",
                EXIT_DEFINITIVE,
            )
        }
        Err(ClaimError::Broken(_)) => leave(
            b"damaged Ardoise volume refused, never reformatted",
            EXIT_DEFINITIVE,
        ),
        Err(ClaimError::Volatile) => leave(b"disk not durable, not formatted", EXIT_DEFINITIVE),
        Err(ClaimError::TooSmall) => leave(b"partition too small", EXIT_DEFINITIVE),
        Err(ClaimError::Io) => leave(b"partition not read", EXIT_DISK),
        Err(ClaimError::Build(_)) => leave(b"partition not formatted", EXIT_DISK),
        Err(ClaimError::Mount(_)) => leave(b"volume not mounted", EXIT_DISK),
    };
    Line::new()
        .text(match origin {
            Origin::Formatted => b"ardoised: blank partition formatted, generation ".as_slice(),
            Origin::Mounted => b"ardoised: Ardoise volume mounted, generation ".as_slice(),
        })
        .decimal(writer.committed().superblock().generation)
        .say();
    // Une opération de clés que le périphérique ou une coupure n'a pas
    // laissé finir : l'ancienne table des clés était encore sur le disque
    // (relecture de la 0.22.0, M1). Le montage l'efface ; c'est dit.
    match writer.old_keys() {
        None => {}
        Some(Old::Erased) => say(b"ardoised: an old key table was left on the disk, erased now\n"),
        Some(Old::Left | Old::Unsettled) => {
            say(b"ardoised: an old key table may be left on the disk, not read or not erased\n");
        }
    }
    if writer.read_only() {
        leave(b"volume mounted read-only", EXIT_DEFINITIVE);
    }
    writer
}
