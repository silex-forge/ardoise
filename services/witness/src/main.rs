//! Témoin du service de fichiers : un programme d'essai, jamais livré.
//!
//! Il tient la place de l'explorateur dans les scénarios. Le manifeste ne
//! lui donne que le droit d'appeler le service :
//!
//! ```text
//! caps = [endpoint:fs]
//! ```
//!
//! Il liste son sous-arbre, lit le fichier d'accueil, puis crée, relit,
//! renomme et supprime un fichier, essaie de sortir de son sous-arbre, et
//! écrit au journal ce qu'il voit. Il écrit ensuite un gros fichier sous
//! un nom d'à côté, l'installe, le copie côté service, et lit l'espace et
//! les dates (0.20.0). Il demande enfin les métadonnées du
//! chemin `essai-mort` : un service construit pour le scénario de relance
//! en meurt, et le témoin constate ce qu'un client voit alors.
#![no_std]
#![no_main]

use ardoise_proto::{Client, Error, Kind, Link, NAME_MAX, OpenFlags, Status};
use ardoise_rt::{Buffer, FsLink, Line, say};
use basalte_sys::{Error as SysError, clock_now, notification_create, process_exit, wait};

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 28] = *b"ARDOISE-TEST-BUILD: witness\n";

/// Poignée de départ : l'appel vers le service.
const FS: u64 = 2;
/// Octets écrits puis relus.
const SIZE: usize = 1000;
/// Gros fichier : la moitié de la mémoire en attente d'`ardoised`, écrit
/// par morceaux et validé en route.
const BIG: u64 = 2 << 20;
/// Morceau d'une écriture du gros fichier, sur la pile (un message en
/// porte moins : le client découpe).
const PIECE: usize = 4 << 10;
/// Validation tous les tant d'octets.
const SYNC_EVERY: u64 = 512 << 10;
/// Attente entre deux essais quand le service ne répond pas.
const PAUSE_NS: u64 = 100_000_000;
/// Essais d'un appel pendant une relance du service.
const TRIES: u32 = 50;

type Fs<'a> = Client<FsLink<'a>>;
type Failure = Error<SysError>;

fn fail(why: &[u8]) -> ! {
    Line::new().text(b"fs-witness: FAILED ").text(why).say();
    process_exit(1)
}

fn need<T>(result: Result<T, Failure>, why: &[u8]) -> T {
    match result {
        Ok(value) => value,
        Err(Error::Refused(status)) => {
            Line::new()
                .text(b"fs-witness: FAILED ")
                .text(why)
                .text(b" refused ")
                .decimal(status.code())
                .say();
            process_exit(1)
        }
        Err(Error::Link(_)) => fail_with(why, b" link"),
        Err(Error::Malformed) => fail_with(why, b" malformed reply"),
        Err(Error::Unsendable) => fail_with(why, b" unsendable"),
    }
}

fn fail_with(why: &[u8], what: &[u8]) -> ! {
    Line::new()
        .text(b"fs-witness: FAILED ")
        .text(why)
        .text(what)
        .say();
    process_exit(1)
}

fn refused<T>(result: Result<T, Failure>, status: Status, why: &[u8]) {
    match result {
        Err(Error::Refused(got)) if got == status => {}
        _ => fail(why),
    }
}

/// Octet `i` du contenu d'essai.
fn pattern(i: usize) -> u8 {
    u8::try_from(i.wrapping_mul(7) % 251).unwrap_or(0)
}

fn list(fs: &mut Fs<'_>) {
    let dir = need(fs.open(b"", OpenFlags::DIRECTORY), b"open home").handle;
    let mut name = [0u8; NAME_MAX];
    let mut after = [0u8; NAME_MAX];
    let mut len = 0usize;
    let mut count = 0u64;
    loop {
        let previous = after.get(..len).unwrap_or(&[]);
        let Some(entry) = need(fs.next_entry(dir, previous, &mut name), b"list") else {
            break;
        };
        let text = name.get(..entry.len).unwrap_or(b"?");
        Line::new()
            .text(b"fs-witness: entry ")
            .text(text)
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
    need(fs.close(dir), b"close home");
    Line::new()
        .text(b"fs-witness: listed ")
        .decimal(count)
        .text(b" entries")
        .say();
}

fn read_welcome(fs: &mut Fs<'_>) {
    let file = need(fs.open(b"Bienvenue.txt", OpenFlags::READ), b"open welcome");
    let mut text = [0u8; 600];
    let count = need(fs.read(file.handle, 0, &mut text), b"read welcome");
    if u64::try_from(count).ok() != Some(file.size) {
        fail(b"welcome size");
    }
    let first = text
        .get(..count)
        .and_then(|bytes| bytes.split(|&b| b == b'\n').next())
        .unwrap_or(b"?");
    Line::new()
        .text(b"fs-witness: read ")
        .decimal(file.size)
        .text(b" bytes: ")
        .text(first)
        .say();
    need(fs.close(file.handle), b"close welcome");
}

fn create_and_read_back(fs: &mut Fs<'_>) {
    need(fs.make_dir(b"essai"), b"make directory");
    let flags = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    let file = need(fs.open(b"essai/neuf.bin", flags), b"create").handle;
    let mut data = [0u8; SIZE];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = pattern(i);
    }
    need(fs.write(file, 0, &data), b"write");
    need(fs.close(file), b"close written");
    need(fs.sync(), b"sync");

    let file = need(fs.open(b"essai/neuf.bin", OpenFlags::READ), b"reopen");
    let mut back = [0u8; SIZE + 24];
    let count = need(fs.read(file.handle, 0, &mut back), b"read back");
    if count != SIZE || file.size != 1000 || back.get(..SIZE) != Some(data.as_slice()) {
        fail(b"content read back differs");
    }
    need(fs.close(file.handle), b"close read");
    Line::new()
        .text(b"fs-witness: created, wrote and read back ")
        .decimal(file.size)
        .text(b" bytes")
        .say();
}

fn rename_and_remove(fs: &mut Fs<'_>) {
    need(
        fs.rename(b"essai/neuf.bin", b"Documents/vieux.bin", false),
        b"rename",
    );
    refused(
        fs.stat_path(b"essai/neuf.bin"),
        Status::NotFound,
        b"old name still there",
    );
    let meta = need(fs.stat_path(b"Documents/vieux.bin"), b"stat renamed");
    if meta.kind != Kind::File || meta.size != 1000 {
        fail(b"renamed metadata");
    }
    say(b"fs-witness: renamed essai/neuf.bin to Documents/vieux.bin\n");

    need(fs.remove(b"Documents/vieux.bin"), b"remove file");
    need(fs.remove(b"essai"), b"remove directory");
    refused(
        fs.stat_path(b"Documents/vieux.bin"),
        Status::NotFound,
        b"removed file still there",
    );
    refused(
        fs.stat_path(b"essai"),
        Status::NotFound,
        b"removed directory",
    );
    let generation = need(fs.sync(), b"sync after removal");
    Line::new()
        .text(b"fs-witness: removed, synced generation ")
        .decimal(generation)
        .say();
}

/// Rien hors du sous-arbre : `system` existe sur le volume, pas pour le
/// témoin ; un chemin qui remonte ne part pas, et, envoyé à la main, il
/// est refusé.
/// Octet du gros fichier à `at`.
fn big_byte(at: u64) -> u8 {
    u8::try_from(at.wrapping_mul(31).wrapping_add(at >> 12) % 253).unwrap_or(0)
}

/// Écrit le gros fichier : sous son nom d'à côté, invisible jusqu'à
/// l'installation, validé tous les `SYNC_EVERY` octets.
fn write_big(fs: &mut Fs<'_>, piece: &mut [u8]) {
    let staged = need(fs.stage(b"Documents/gros.bin"), b"stage");
    let mut at = 0u64;
    while at < BIG {
        for (i, byte) in piece.iter_mut().enumerate() {
            *byte = big_byte(at.saturating_add(i as u64));
        }
        need(fs.write(staged.handle, at, piece), b"write piece");
        at = at.saturating_add(piece.len() as u64);
        if at.is_multiple_of(SYNC_EVERY) {
            need(fs.sync(), b"sync piece");
        }
        if at == BIG / 2 {
            // À mi-chemin : le nom final n'existe pas encore.
            refused(
                fs.stat_path(b"Documents/gros.bin"),
                Status::NotFound,
                b"half-written file visible",
            );
        }
    }
    need(fs.install(&staged, false), b"install");
    need(fs.sync(), b"sync installed");
}

/// Relit `path` entier et le compare au gros fichier.
fn check_big(fs: &mut Fs<'_>, path: &[u8], piece: &mut [u8]) {
    let file = need(fs.open(path, OpenFlags::READ), b"open big");
    if file.size != BIG {
        fail(b"big file size");
    }
    let mut at = 0u64;
    while at < BIG {
        let n = need(fs.read(file.handle, at, piece), b"read big");
        if n == 0 {
            fail(b"big file short");
        }
        for (i, byte) in piece.iter().take(n).enumerate() {
            if *byte != big_byte(at.saturating_add(i as u64)) {
                fail(b"big file content");
            }
        }
        at = at.saturating_add(n as u64);
    }
    need(fs.close(file.handle), b"close big");
}

/// Copie côté service : quelques messages pour 2 Mio.
fn copy_big(fs: &mut Fs<'_>) -> u64 {
    let from = need(
        fs.open(b"Documents/gros.bin", OpenFlags::READ),
        b"open source",
    )
    .handle;
    let flags = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    let to = need(fs.open(b"Documents/copie.bin", flags), b"open copy").handle;
    let (mut at, mut calls) = (0u64, 0u64);
    loop {
        let n = need(
            fs.copy_range(from, at, to, at, ardoise_proto::COPY_MAX),
            b"copy",
        );
        calls = calls.saturating_add(1);
        if n == 0 {
            break;
        }
        at = at.saturating_add(u64::from(n));
    }
    need(fs.close(from), b"close source");
    need(fs.close(to), b"close copy");
    need(fs.sync(), b"sync copy");
    if at != BIG {
        fail(b"copy length");
    }
    calls
}

/// Gros fichier, copie côté service, espace et dates (0.20.0).
fn blocks_space_dates(fs: &mut Fs<'_>) {
    let before = need(fs.space(), b"space");
    let mut piece = [0u8; PIECE];
    write_big(fs, &mut piece);
    check_big(fs, b"Documents/gros.bin", &mut piece);
    let calls = copy_big(fs);
    check_big(fs, b"Documents/copie.bin", &mut piece);
    let after = need(fs.space(), b"space after");
    // Deux copies de 2 Mio : au moins 4 Mio de moins, au compte comme au
    // volume.
    if after.free.saturating_add(2 * BIG) > before.free
        || after.used < before.used.saturating_add(2 * BIG)
        || after.free > after.total
    {
        fail(b"space does not follow");
    }
    // Dates : connues si Basalte a l'heure UTC, inconnues sinon — jamais
    // inventées.
    let meta = need(fs.stat_path(b"Documents/copie.bin"), b"stat copy");
    let utc = clock_now(1).ok();
    let dates = match (utc, meta.created, meta.modified) {
        (None, None, None) => b"unknown (no UTC time)".as_slice(),
        (Some(now), Some(c), Some(m)) if c <= m && m <= now => b"known (UTC)",
        _ => fail(b"dates"),
    };
    need(fs.remove(b"Documents/gros.bin"), b"remove big");
    need(fs.remove(b"Documents/copie.bin"), b"remove copy");
    need(fs.sync(), b"sync removed");
    let back = need(fs.space(), b"space back");
    if back.used != before.used {
        fail(b"space not given back");
    }
    Line::new()
        .text(b"fs-witness: staged ")
        .decimal(BIG)
        .text(b" bytes, installed, copied by the service in ")
        .decimal(calls)
        .text(b" calls, space followed, dates ")
        .text(dates)
        .say();
}

fn confined(fs: &mut Fs<'_>) {
    refused(fs.stat_path(b"system"), Status::NotFound, b"system visible");
    refused(fs.stat_path(b"home"), Status::NotFound, b"home visible");
    if !matches!(fs.stat_path(b"../system/version"), Err(Error::Unsendable)) {
        fail(b"climbing path sent");
    }
    let mut reply = [0u8; 256];
    for path in [b"../system/version".as_slice(), b"/system", b".."] {
        match fs.link_mut().call([7, 0, 0, 0], path, &mut reply) {
            Ok((words, 0)) if words == [Status::InvalidName.code(), 0, 0, 0] => {}
            _ => fail(b"climbing path not refused"),
        }
    }
    say(b"fs-witness: confined to its subtree\n");
}

fn pause() {
    let Ok(notification) = notification_create() else {
        fail(b"notification")
    };
    let Ok(now) = clock_now(0) else {
        fail(b"clock")
    };
    // Personne ne lève cette notification : l'attente dure son échéance.
    let _ = wait(notification, now.saturating_add(PAUSE_NS));
    let _ = basalte_sys::handle_close(notification);
}

/// Ce qu'un client voit quand le service meurt : un appel qui échoue ou
/// qui attend le remplaçant, puis des poignées d'avant qui ne valent plus.
fn death(fs: &mut Fs<'_>) {
    let held = need(fs.open(b"Bienvenue.txt", OpenFlags::READ), b"open held").handle;
    need(fs.make_dir(b"avant-la-mort"), b"make marker");
    let mut tries = 0u32;
    loop {
        match fs.stat_path(b"essai-mort") {
            Err(Error::Refused(Status::NotFound)) => break,
            Err(Error::Link(_)) if tries < TRIES => {
                tries = tries.saturating_add(1);
                pause();
            }
            _ => fail(b"service never came back"),
        }
    }
    match fs.stat(held) {
        Ok(_) => {
            need(fs.close(held), b"close held");
            need(fs.remove(b"avant-la-mort"), b"remove marker");
            say(b"fs-witness: service stayed alive\n");
        }
        Err(Error::Refused(Status::BadHandle)) => {
            // Le volume en mémoire du remplaçant est neuf.
            refused(
                fs.stat_path(b"avant-la-mort"),
                Status::NotFound,
                b"marker survived a memory volume",
            );
            read_welcome(fs);
            Line::new()
                .text(b"fs-witness: service restarted, old handle refused, volume fresh, ")
                .decimal(u64::from(tries))
                .text(b" failed calls")
                .say();
        }
        _ => fail(b"held handle after the death"),
    }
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
    list(&mut fs);
    read_welcome(&mut fs);
    create_and_read_back(&mut fs);
    rename_and_remove(&mut fs);
    confined(&mut fs);
    blocks_space_dates(&mut fs);
    death(&mut fs);
    list(&mut fs);
    say(b"fs-witness: done\n");
    process_exit(0)
}
