//! Témoin du service ext4 : un programme d'essai, jamais livré.
//!
//! Il tient la place de l'explorateur devant `ext4d`. Le manifeste ne lui
//! donne que le droit d'appeler le service :
//!
//! ```text
//! caps = [endpoint:ext4]
//! ```
//!
//! Il liste la racine du volume, lit un fichier, un fichier au fond d'un
//! dossier, la cible d'un lien (sans la suivre) et un fichier creux, puis
//! constate que rien ne s'écrit, et écrit au journal ce qu'il voit.
#![no_std]
#![no_main]
#![cfg_attr(feature = "essai-hostile", allow(dead_code))]

use ardoise_proto::{Client, DATA_MAX, Error, Kind, NAME_MAX, OpenFlags, Status};
use ardoise_rt::{Buffer, FsLink, Line, say};
use basalte_sys::{Error as SysError, process_exit};

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 33] = *b"ARDOISE-TEST-BUILD: ext4-witness\n";

/// Poignée de départ : l'appel vers le service.
const FS: u64 = 2;
/// Le trou du fichier creux : de l'octet 5 à cet octet.
const HOLE_END: u64 = 65_536;

type Fs<'a> = Client<FsLink<'a>>;
type Failure = Error<SysError>;

fn fail(why: &[u8]) -> ! {
    Line::new().text(b"ext4-witness: FAILED ").text(why).say();
    process_exit(1)
}

fn need<T>(result: Result<T, Failure>, why: &[u8]) -> T {
    match result {
        Ok(value) => value,
        Err(Error::Refused(status)) => {
            Line::new()
                .text(b"ext4-witness: FAILED ")
                .text(why)
                .text(b" refused ")
                .decimal(status.code())
                .say();
            process_exit(1)
        }
        Err(_) => fail(why),
    }
}

/// Une modification refusée : le droit est en lecture (`Denied`), et le
/// volume le serait de toute façon (`ReadOnly`).
fn unwritable<T>(result: Result<T, Failure>, why: &[u8]) {
    match result {
        Err(Error::Refused(Status::Denied | Status::ReadOnly)) => {}
        _ => fail(why),
    }
}

fn list(fs: &mut Fs<'_>) {
    let dir = need(fs.open(b"", OpenFlags::DIRECTORY), b"open root").handle;
    let mut name = [0u8; NAME_MAX];
    let mut after = [0u8; NAME_MAX];
    let mut len = 0usize;
    let mut count = 0u64;
    loop {
        let previous = after.get(..len).unwrap_or(&[]);
        let Some(entry) = need(fs.next_entry(dir, previous, &mut name), b"list") else {
            break;
        };
        Line::new()
            .text(b"ext4-witness: entry ")
            .text(name.get(..entry.len).unwrap_or(b"?"))
            .text(match entry.meta.kind {
                Kind::File => b" file ",
                Kind::Directory => b" directory ",
                Kind::Link => b" link ",
                Kind::Other => b" other ",
            })
            .decimal(entry.meta.size)
            .say();
        after = name;
        len = entry.len;
        count = count.saturating_add(1);
    }
    need(fs.close(dir), b"close root");
    Line::new()
        .text(b"ext4-witness: listed ")
        .decimal(count)
        .text(b" entries")
        .say();
}

/// Lit le fichier `path` et écrit sa première ligne.
fn first_line(fs: &mut Fs<'_>, path: &[u8]) {
    let file = need(fs.open(path, OpenFlags::READ), b"open file");
    let mut text = [0u8; 200];
    let count = need(fs.read(file.handle, 0, &mut text), b"read file");
    if u64::try_from(count).ok() != Some(file.size) {
        fail(b"file size");
    }
    let first = text
        .get(..count)
        .and_then(|bytes| bytes.split(|&b| b == b'\n').next())
        .unwrap_or(b"?");
    Line::new()
        .text(b"ext4-witness: read ")
        .text(path)
        .text(b", ")
        .decimal(file.size)
        .text(b" bytes: ")
        .text(first)
        .say();
    need(fs.close(file.handle), b"close file");
}

/// Compte des réponses d'un volume hostile.
#[cfg(feature = "essai-hostile")]
#[derive(Default)]
struct Survey {
    served: u64,
    refused: u64,
}

#[cfg(feature = "essai-hostile")]
impl Survey {
    /// Range une réponse. Un refus typé est une réponse ; un transport
    /// coupé ou une réponse hors protocole, non : le service est tombé ou
    /// ment.
    fn note<T>(&mut self, result: Result<T, Failure>) -> Option<T> {
        match result {
            Ok(value) => {
                self.served = self.served.saturating_add(1);
                Some(value)
            }
            Err(Error::Refused(_)) => {
                self.refused = self.refused.saturating_add(1);
                None
            }
            Err(Error::Link(_)) => fail(b"service gone"),
            Err(_) => fail(b"answer outside the protocol"),
        }
    }

    /// Ouvre, liste ou lit tout ce que la racine nomme, quoi que le volume
    /// réponde : au plus 64 entrées, 256 Kio par fichier.
    fn walk(&mut self, fs: &mut Fs<'_>) {
        let Some(root) = self.note(fs.open(b"", OpenFlags::DIRECTORY)) else {
            return;
        };
        let mut name = [0u8; NAME_MAX];
        let mut after = [0u8; NAME_MAX];
        let mut len = 0usize;
        for _ in 0..64 {
            let previous = after.get(..len).unwrap_or(&[]);
            let Some(Some(entry)) = self.note(fs.next_entry(root.handle, previous, &mut name))
            else {
                break;
            };
            after = name;
            len = entry.len;
            let path = name.get(..entry.len).unwrap_or(b"?");
            match entry.meta.kind {
                Kind::File => self.file(fs, path),
                Kind::Directory => self.directory(fs, path),
                Kind::Link => {
                    let _ = self.note(fs.read_link(path, &mut [0u8; DATA_MAX]));
                }
                Kind::Other => {}
            }
        }
        let _ = self.note(fs.close(root.handle));
    }

    fn file(&mut self, fs: &mut Fs<'_>, path: &[u8]) {
        let Some(file) = self.note(fs.open(path, OpenFlags::READ)) else {
            return;
        };
        let mut data = [0u8; 200];
        let mut at = 0u64;
        while at < 256 * 1024 {
            match self.note(fs.read(file.handle, at, &mut data)) {
                Some(count) if count > 0 => {
                    at = at.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
                }
                _ => break,
            }
        }
        let _ = self.note(fs.close(file.handle));
    }

    fn directory(&mut self, fs: &mut Fs<'_>, path: &[u8]) {
        let Some(dir) = self.note(fs.open(path, OpenFlags::DIRECTORY)) else {
            return;
        };
        let mut name = [0u8; NAME_MAX];
        let mut after = [0u8; NAME_MAX];
        let mut len = 0usize;
        for _ in 0..64 {
            let previous = after.get(..len).unwrap_or(&[]);
            let Some(Some(entry)) = self.note(fs.next_entry(dir.handle, previous, &mut name))
            else {
                break;
            };
            after = name;
            len = entry.len;
        }
        let _ = self.note(fs.close(dir.handle));
    }
}

/// Volume aux inodes absurdes : tout est demandé, tout refus typé est
/// admis, et le service doit répondre encore après.
#[cfg(feature = "essai-hostile")]
fn hostile(fs: &mut Fs<'_>) -> ! {
    let mut survey = Survey::default();
    survey.walk(fs);
    // Une seconde passe : le service a survécu à la première.
    let first = (survey.served, survey.refused);
    survey.walk(fs);
    if (survey.served, survey.refused) != (first.0.saturating_mul(2), first.1.saturating_mul(2)) {
        fail(b"second pass differs");
    }
    Line::new()
        .text(b"ext4-witness: hostile volume surveyed twice, ")
        .decimal(first.0)
        .text(b" answers, ")
        .decimal(first.1)
        .text(b" refusals each time")
        .say();
    say(b"ext4-witness: done\n");
    process_exit(0)
}

/// Un lien est une donnée : sa cible se lit, il ne s'ouvre pas.
fn link(fs: &mut Fs<'_>) {
    let mut target = [0u8; DATA_MAX];
    let len = need(fs.read_link(b"lien", &mut target), b"read link");
    match fs.open(b"lien", OpenFlags::READ) {
        Err(Error::Refused(Status::NotAFile)) => {}
        _ => fail(b"link opened"),
    }
    Line::new()
        .text(b"ext4-witness: link lien -> ")
        .text(target.get(..len).unwrap_or(b"?"))
        .text(b", not followed")
        .say();
}

/// Fichier creux : `debut`, un trou qui se lit comme des zéros, `fin`.
fn sparse(fs: &mut Fs<'_>) {
    let file = need(fs.open(b"creux.bin", OpenFlags::READ), b"open sparse");
    let mut head = [0xAAu8; 300];
    let count = need(fs.read(file.handle, 0, &mut head), b"read sparse");
    let hole = head.get(5..).unwrap_or(&[1]);
    if count != head.len() || head.get(..5) != Some(b"debut") || hole.iter().any(|&b| b != 0) {
        fail(b"sparse head");
    }
    let mut tail = [0xAAu8; 16];
    let from = HOLE_END.saturating_sub(4);
    let count = need(fs.read(file.handle, from, &mut tail), b"read sparse tail");
    if tail.get(..count) != Some(b"\0\0\0\0fin") || file.size != HOLE_END.saturating_add(3) {
        fail(b"sparse tail");
    }
    need(fs.close(file.handle), b"close sparse");
    Line::new()
        .text(b"ext4-witness: sparse file of ")
        .decimal(file.size)
        .text(b" bytes, hole read as zeros")
        .say();
}

fn read_only(fs: &mut Fs<'_>) {
    let create = OpenFlags::CREATE.union(OpenFlags::WRITE);
    unwritable(fs.open(b"nouveau", create), b"file created");
    unwritable(fs.make_dir(b"nouveau"), b"directory created");
    unwritable(fs.remove(b"bonjour.txt"), b"file removed");
    unwritable(
        fs.rename(b"bonjour.txt", b"autre.txt", false),
        b"file renamed",
    );
    unwritable(
        fs.open(b"bonjour.txt", OpenFlags::WRITE),
        b"file opened for writing",
    );
    unwritable(fs.sync(), b"volume synced");
    say(b"ext4-witness: nothing can be written\n");
}

// Le point d'entrée que `basalte-sys` appelle doit garder son nom, et le
// tampon de messages se prend au mot de départ.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de départ donné par `init` à ce fil, le
    // fil initial ; aucun autre `Buffer` n'est construit.
    let Some(mut buffer) = (unsafe { Buffer::new(word) }) else {
        fail(b"no message buffer")
    };
    let mut fs = Client::new(FsLink {
        endpoint: FS,
        buffer: &mut buffer,
    });
    #[cfg(feature = "essai-hostile")]
    hostile(&mut fs);
    #[cfg(not(feature = "essai-hostile"))]
    {
        list(&mut fs);
        first_line(&mut fs, b"bonjour.txt");
        first_line(&mut fs, b"dossier/sous/profond.txt");
        link(&mut fs);
        sparse(&mut fs);
        read_only(&mut fs);
        first_line(&mut fs, b"bonjour.txt");
        say(b"ext4-witness: done\n");
        process_exit(0)
    }
}
