//! Images chiffrées (0.19.0) pour le corpus du lecteur indépendant et le
//! fuzzing : un volume activé, `prive` dans un domaine chiffré où chaque
//! fichier est scellé (en ligne, liste d'étendues, arbre d'étendues), et
//! `home` en clair. Phrase publique, aléa tiré de la graine du cas.

use ardoise_core::{
    Budget, BuildOptions, Dir, EntropySource, FsWriter, MemDevice, RandomError, WriteOptions, build,
};
use ardoise_format::{DomainKind, OBJ_ROOT, ObjectKind};

use crate::rng::{Rng, RngExt};

/// La phrase des images d'essai : publique.
pub const PHRASE: &[u8] = b"phrase publique du corpus";

/// L'aléa d'une image : le générateur du cas.
struct Seeded(Rng);

impl EntropySource for Seeded {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        self.0.fill(out);
        Ok(())
    }
}

fn put(w: &mut FsWriter<MemDevice>, dir: u64, name: &[u8], pieces: &[(u64, Vec<u8>)]) {
    let b = &mut Budget::new(1 << 22);
    let id = w.create(dir, name, ObjectKind::File, b).expect("fichier");
    for (offset, data) in pieces {
        w.write_at(id, *offset, data, b).expect("écriture");
    }
}

/// Image chiffrée, verrouillée une fois relue : ses fichiers scellés se
/// listent sans leur contenu ; rend aussi sa clé de secours.
pub fn encrypted_image(rng: &mut Rng) -> (MemDevice, [u8; 32]) {
    const BLOCKS: u64 = 1536;
    let mut dev = MemDevice::new(BLOCKS);
    let opts = BuildOptions {
        total_blocks: BLOCKS,
        uuid: [9; 16],
        time: 1_000,
        reserved_blocks: None,
    };
    build(&mut dev, &Dir::new(), &opts).expect("construction");
    let mut w = FsWriter::mount(dev, WriteOptions::default()).expect("montage");
    w.set_entropy(Box::new(Seeded(Rng::new(rng.next_u64()))))
        .expect("aléa");
    let recovery = w.activate(PHRASE).expect("activation");
    let b = &mut Budget::new(1 << 22);
    let prive = w
        .create(OBJ_ROOT, b"prive", ObjectKind::Directory, b)
        .expect("prive");
    let home = w
        .create(OBJ_ROOT, b"home", ObjectKind::Directory, b)
        .expect("home");
    let sealed = w
        .create_encrypted_domain(u64::MAX, 0, 0, DomainKind::Config)
        .expect("domaine chiffré");
    w.set_domain(prive, sealed, b).expect("domaine");
    let clear = w
        .create_domain(u64::MAX, 0, 0, DomainKind::User)
        .expect("domaine");
    w.set_domain(home, clear, b).expect("domaine");
    // En ligne, jusqu'à la borne scellée.
    let small = 1 + rng.index(3032);
    put(&mut w, prive, b"court", &[(0, rng.bytes(small))]);
    // Liste : quelques étendues.
    let blocks = 2 + rng.index(20);
    put(&mut w, prive, b"liste", &[(0, rng.bytes(blocks * 4096))]);
    // Arbre : plus d'étendues (de 16 blocs au plus) que n'en tient un
    // nœud scellé (42).
    let blocks = 43 * 16 + rng.index(64);
    let len = blocks * 4096 - rng.index(4096);
    let pieces = [(0, rng.bytes(len))];
    put(&mut w, prive, b"arbre", &pieces);
    let len = 1 + rng.index(9000);
    put(&mut w, home, b"clair.txt", &[(0, rng.bytes(len))]);
    w.sync().expect("validation");
    (w.into_device(), recovery)
}
