//! Le volume en mémoire, formaté à chaque démarrage : ce que fait
//! `ardoised` construit sans `partition`.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_core::{
    BlockDevice, BlockDeviceMut, BuildOptions, Dir, Entry, FsWriter, IoError, MemDevice,
    WriteOptions, build,
};
use ardoise_format::Block;
use ardoise_serve::{ArdoiseVolume, Server};

use crate::{EXIT_VOLUME, PENDING_BYTES, fail};

/// Taille du volume en mémoire : 2 048 blocs, 8 Mio.
pub const VOLUME_BLOCKS: u64 = 2048;
/// Le volume en mémoire. Il dit la vérité sur lui-même : rien de ce qu'il
/// reçoit n'est durable.
pub struct RamDisk(MemDevice);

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
pub fn volume(now: u64) -> Server<ArdoiseVolume<RamDisk>> {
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
