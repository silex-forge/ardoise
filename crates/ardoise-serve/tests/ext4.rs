//! Un volume ext4 fait par `mke2fs`, servi par le protocole de fichiers
//! et relu par la crate cliente : le chemin entier de l'explorateur.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use ardoise_core::MemDevice;
use ardoise_ext4::Ext4;
use ardoise_proto::{Client, DATA_MAX, Error, Kind, Link, NAME_MAX, OpenFlags, Status, Words};
use ardoise_serve::{Ext4Volume, Server};

type Shared = Rc<RefCell<Server<Ext4Volume<MemDevice>>>>;

struct Loop {
    server: Shared,
    caller: u64,
}

impl Link for Loop {
    type Error = ();

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), ()> {
        Ok(self
            .server
            .borrow_mut()
            .serve(self.caller, words, data, 0, reply))
    }
}

fn source() -> std::path::PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("target/ext4-images");
    // Une seule fabrication par processus ; entre processus, le script
    // tient un verrou et met les images en place d'un coup (0.21.3).
    static MADE: std::sync::Once = std::sync::Once::new();
    MADE.call_once(|| {
        if !dir.join("pret").exists() {
            let made = std::process::Command::new(root.join("scripts/images-ext4.sh"))
                .arg(&dir)
                .output()
                .expect("scripts/images-ext4.sh (e2fsprogs, python3) est nécessaire à cet essai");
            assert!(made.status.success());
        }
    });
    dir
}

fn served(image: &str, subtree: &[u8]) -> Client<Loop> {
    let bytes = std::fs::read(source().join(image)).unwrap();
    let len = bytes.len() as u64;
    let fs = Ext4::mount(MemDevice::from_bytes(&bytes), 0, len).unwrap();
    let mut server = Server::new(Ext4Volume::new(fs));
    server.grant(7, subtree, false).unwrap();
    Client::new(Loop {
        server: Rc::new(RefCell::new(server)),
        caller: 7,
    })
}

fn refused<T: std::fmt::Debug>(result: Result<T, Error<()>>, status: Status) {
    assert_eq!(result.err(), Some(Error::Refused(status)));
}

fn names(c: &mut Client<Loop>, path: &[u8]) -> Vec<(String, Kind, u64)> {
    let dir = c.open(path, OpenFlags::DIRECTORY).unwrap();
    let mut out: Vec<(String, Kind, u64)> = Vec::new();
    let mut name = [0u8; NAME_MAX];
    loop {
        let after = out.last().map(|e| e.0.clone()).unwrap_or_default();
        let Some(entry) = c
            .next_entry(dir.handle, after.as_bytes(), &mut name)
            .unwrap()
        else {
            break;
        };
        let text = String::from_utf8(name[..entry.len].to_vec()).unwrap();
        out.push((text, entry.meta.kind, entry.meta.size));
    }
    c.close(dir.handle).unwrap();
    out
}

#[test]
#[cfg_attr(miri, ignore = "images faites par mke2fs : hors de portée de Miri")]
fn an_ext4_volume_is_explored_through_the_protocol() {
    for image in ["defaut.img", "petit.img", "enligne.img", "sanssomme.img"] {
        let mut c = served(image, b"");
        let root = names(&mut c, b"");
        let expected = [
            ("bonjour.txt", Kind::File, 13),
            ("creux.bin", Kind::File, (1 << 20) + 3),
            ("dossier", Kind::Directory, 0),
            ("grand", Kind::Directory, 0),
            ("gros.bin", Kind::File, 300_000),
            ("lien", Kind::Link, 11),
            ("lien-long", Kind::Link, 105),
            ("lost+found", Kind::Directory, 0),
            ("morcele.bin", Kind::File, 180_224),
            ("moyen.txt", Kind::File, 100),
            // Un nom réservé chez Ardoise, ici un fichier comme un autre.
            ("reste.~sfs", Kind::File, 26),
            ("vide", Kind::File, 0),
        ];
        let expected: Vec<_> = expected
            .iter()
            .map(|e| (e.0.to_string(), e.1, e.2))
            .collect();
        assert_eq!(root, expected, "{image}");
        assert_eq!(names(&mut c, b"grand").len(), 400);
        // Le nom qui n'est pas de l'UTF-8 n'est pas listé.
        assert_eq!(
            names(&mut c, b"dossier"),
            [("sous".to_string(), Kind::Directory, 0)]
        );

        let file = c.open(b"gros.bin", OpenFlags::READ).unwrap();
        assert_eq!((file.kind, file.size), (Kind::File, 300_000));
        let mut content = vec![0u8; 300_001];
        assert_eq!(c.read(file.handle, 0, &mut content), Ok(300_000));
        let wanted = std::fs::read(source().join("arbre/gros.bin")).unwrap();
        assert!(content[..300_000] == wanted[..]);
        let meta = c.stat_path(b"dossier/sous/profond.txt").unwrap();
        assert_eq!((meta.kind, meta.size), (Kind::File, 8));
        assert_eq!(meta.modified, Some(1_797_163_200_000_000_000));

        // Un lien : lu, jamais suivi, jamais ouvert.
        let mut target = [0u8; DATA_MAX];
        assert_eq!(c.read_link(b"lien", &mut target), Ok(11));
        assert_eq!(&target[..11], b"bonjour.txt");
        assert_eq!(c.read_link(b"lien-long", &mut target), Ok(105));
        refused(c.read_link(b"bonjour.txt", &mut target), Status::NotALink);
        refused(c.read_link(b"dossier", &mut target), Status::NotALink);
        refused(c.read_link(b"absent", &mut target), Status::NotFound);
        refused(c.open(b"lien", OpenFlags::READ), Status::NotAFile);
        refused(c.open(b"lien", OpenFlags::DIRECTORY), Status::NotADirectory);
        refused(c.stat_path(b"lien/x"), Status::NotADirectory);
        assert_eq!(c.stat_path(b"lien").unwrap().kind, Kind::Link);
    }
}

#[test]
#[cfg_attr(miri, ignore = "images faites par mke2fs : hors de portée de Miri")]
fn nothing_is_ever_written_to_an_ext4_volume() {
    let bytes = std::fs::read(source().join("defaut.img")).unwrap();
    let fs = Ext4::mount(MemDevice::from_bytes(&bytes), 0, bytes.len() as u64).unwrap();
    let mut server = Server::new(Ext4Volume::new(fs));
    // Même un client à qui l'on accorderait l'écriture.
    server.grant(7, b"", true).unwrap();
    let server = Rc::new(RefCell::new(server));
    let mut c = Client::new(Loop {
        server: Rc::clone(&server),
        caller: 7,
    });
    let create = OpenFlags::CREATE.union(OpenFlags::WRITE);
    refused(c.open(b"nouveau", create), Status::ReadOnly);
    refused(c.make_dir(b"nouveau"), Status::ReadOnly);
    refused(c.remove(b"vide"), Status::ReadOnly);
    refused(c.rename(b"vide", b"plein", false), Status::ReadOnly);
    refused(c.sync(), Status::ReadOnly);
    let file = c.open(b"bonjour.txt", OpenFlags::WRITE).unwrap();
    refused(c.write(file.handle, 0, b"x"), Status::ReadOnly);
    refused(c.truncate(file.handle, 0), Status::ReadOnly);
    refused(
        c.open(b"bonjour.txt", OpenFlags::WRITE.union(OpenFlags::TRUNCATE)),
        Status::ReadOnly,
    );
    drop(c);
    let server = Rc::try_unwrap(server).ok().unwrap().into_inner();
    let after = server.into_volume().into_device().to_bytes();
    assert!(after == bytes, "le volume a changé");
}

#[test]
#[cfg_attr(miri, ignore = "images faites par mke2fs : hors de portée de Miri")]
fn a_client_sees_only_the_subtree_it_was_granted() {
    let mut c = served("defaut.img", b"dossier/sous");
    assert_eq!(
        names(&mut c, b""),
        [("profond.txt".to_string(), Kind::File, 8)]
    );
    refused(c.stat_path(b"bonjour.txt"), Status::NotFound);
    // Remonter ne part même pas.
    assert_eq!(
        c.stat_path(b"../bonjour.txt").err(),
        Some(Error::Unsendable)
    );
}
