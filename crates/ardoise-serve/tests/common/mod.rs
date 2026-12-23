//! Ce que partagent les essais du service : un transport en mémoire, un
//! volume Ardoise en mémoire, des clients nommés.

// Chaque essai n'en prend qu'une partie.
#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::Rc;

use ardoise_core::{
    BlockDeviceMut, BuildOptions, Dir, Entry, FsWriter, MemDevice, WriteOptions, build,
};
use ardoise_proto::{Client, DATA_MAX, Error, Link, NAME_MAX, OpenFlags, Status, Words};
use ardoise_serve::{ArdoiseVolume, Server};

/// Un serveur partagé entre clients, sur un disque en mémoire (ou sur un
/// disque d'essai qui l'enveloppe).
pub type Shared<D = MemDevice> = Rc<RefCell<Server<ArdoiseVolume<D>>>>;

/// Transport en mémoire : l'appelant `caller`, à une horloge qui avance.
pub struct Loop<D: BlockDeviceMut = MemDevice> {
    pub server: Shared<D>,
    pub caller: u64,
}

impl<D: BlockDeviceMut> Link for Loop<D> {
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
            .serve(self.caller, words, data, 1_000, reply))
    }

    /// La poignée que le service ferait donner par le noyau : ici son
    /// étiquette elle-même, avec laquelle un essai fait parler un client.
    fn call_taking(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize, Option<u64>), ()> {
        let (words, len) = self.call(words, data, reply)?;
        Ok((words, len, self.server.borrow_mut().take_given()))
    }
}

pub fn tree(spec: &[(&str, &[u8])]) -> Dir {
    let mut root = Dir::new();
    for (path, content) in spec {
        let mut dir = &mut root;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() {
                continue;
            }
            if parts.peek().is_none() {
                dir.entries
                    .insert(part.as_bytes().to_vec(), Entry::File(content.to_vec()));
            } else {
                let entry = dir
                    .entries
                    .entry(part.as_bytes().to_vec())
                    .or_insert_with(|| Entry::Dir(Dir::new()));
                let Entry::Dir(next) = entry else {
                    panic!("{path}")
                };
                dir = next;
            }
        }
    }
    root
}

pub fn volume(spec: &[(&str, &[u8])], blocks: u64, options: WriteOptions) -> Shared {
    let mut device = MemDevice::new(blocks);
    let build_options = BuildOptions {
        total_blocks: blocks,
        uuid: [7; 16],
        time: 1,
        reserved_blocks: None,
    };
    build(&mut device, &tree(spec), &build_options).unwrap();
    let writer = FsWriter::mount(device, options).unwrap();
    Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(writer))))
}

pub const SPEC: &[(&str, &[u8])] = &[
    ("home/lisezmoi.txt", b"bonjour"),
    ("home/docs/a.txt", b"a"),
    ("autre/secret.txt", b"secret"),
    ("system/config", b"x"),
];

/// Volume d'essai : l'appelant 1 tient `home`, l'appelant 2 `autre`,
/// l'appelant 3 `home` en lecture seule.
pub fn world() -> Shared {
    let server = volume(SPEC, 1024, WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        s.grant(1, b"home", true).unwrap();
        s.grant(2, b"autre", true).unwrap();
        s.grant(3, b"home", false).unwrap();
    }
    server
}

pub fn client<D: BlockDeviceMut>(server: &Shared<D>, caller: u64) -> Client<Loop<D>> {
    Client::new(Loop {
        server: Rc::clone(server),
        caller,
    })
}

pub fn refused<T: std::fmt::Debug>(result: Result<T, Error<()>>, status: Status) {
    assert_eq!(result.err(), Some(Error::Refused(status)));
}

pub const RW: OpenFlags = OpenFlags::WRITE;
pub const NEW: OpenFlags = OpenFlags::WRITE.union(OpenFlags::CREATE);

pub fn names(c: &mut Client<Loop>, path: &[u8]) -> Vec<String> {
    let dir = c.open(path, OpenFlags::DIRECTORY).unwrap().handle;
    let mut out = Vec::new();
    let mut name = [0; NAME_MAX];
    let mut after = Vec::new();
    while let Some(entry) = c.next_entry(dir, &after, &mut name).unwrap() {
        after = name[..entry.len].to_vec();
        out.push(String::from_utf8(after.clone()).unwrap());
    }
    c.close(dir).unwrap();
    out
}

pub fn content<D: BlockDeviceMut>(c: &mut Client<Loop<D>>, path: &[u8]) -> Vec<u8> {
    let opened = c.open(path, OpenFlags::READ).unwrap();
    let mut buf = vec![0; opened.size as usize + 10];
    let n = c.read(opened.handle, 0, &mut buf).unwrap();
    c.close(opened.handle).unwrap();
    buf.truncate(n);
    buf
}
