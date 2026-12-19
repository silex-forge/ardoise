//! Témoin des dossiers privés : un programme d'essai, jamais livré.
//!
//! Le même programme tient trois rôles du manifeste `prive`, qu'il
//! reconnaît à ses capacités et à ce que le service lui répond :
//!
//! ```text
//! bureau   caps = [endpoint:fs, receive, power, log]        (partage)
//! reseau   caps = [endpoint:fs, endpoint:bureau, log]       (prive)
//! intrus   caps = [endpoint:fs, endpoint:bureau, log]       (hors table)
//! ```
//!
//! `reseau` range sa phrase dans son dossier privé, vérifie qu'il n'atteint
//! pas `home`, puis appelle le bureau ; `intrus` constate qu'il est refusé
//! et l'appelle aussi. Le bureau attend les deux appels, puis tente
//! d'atteindre la phrase de `reseau` par `..`, par un chemin absolu, par
//! son nom, par une poignée dérivée, et par la demande du dossier privé ;
//! il n'y trouve rien, a son propre dossier privé, et éteint la machine.
#![no_std]
#![no_main]

use ardoise_proto::{Client, DATA_MAX, Error, Link, NAME_MAX, OpenFlags, Status, Words};
use ardoise_rt::{Buffer, FsLink, Line, say};
use basalte_sys::start::{Cap, start_block};
use basalte_sys::{
    INFO_NOTIFICATION, POWER_OFF, call, clock_now, message_info, process_exit, receive, reply,
    system_power,
};

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 36] = *b"ARDOISE-TEST-BUILD: private-witness\n";

/// Rang du service de fichiers dans le manifeste `prive`.
const FS_RANK: u8 = 0;
/// Rang du bureau dans le manifeste `prive`.
const BUREAU_RANK: u8 = 1;
/// Rangs de `reseau` et de l'intrus : les étiquettes de leurs appels.
const RESEAU_RANK: u64 = 2;
const INTRUDER_RANK: u64 = 3;
/// Étiquette du protocole entre témoins.
const LABEL: u32 = 0x5052_4956;
/// Ce que dit un témoin au bureau.
const RESEAU_DONE: u64 = 1;
const INTRUDER_DONE: u64 = 2;
const SECOND: u64 = 1_000_000_000;

const PHRASE_FILE: &[u8] = b".reseau";
const PHRASE: &[u8] = b"maison:phrase secrete";

type Fs<'a> = Client<FsLink<'a>>;

fn fail(why: &[u8]) -> ! {
    Line::new()
        .text(b"private-witness: FAILED ")
        .text(why)
        .say();
    process_exit(1)
}

fn check(ok: bool, why: &[u8]) {
    if !ok {
        fail(why);
    }
}

/// Le contenu de `path`, comparé à `expected`.
fn holds(fs: &mut Fs<'_>, path: &[u8], expected: &[u8]) -> bool {
    let Ok(opened) = fs.open(path, OpenFlags::READ) else {
        return false;
    };
    let mut buf = [0u8; 64];
    let read = fs.read(opened.handle, 0, &mut buf);
    let _ = fs.close(opened.handle);
    matches!(read, Ok(len) if buf.get(..len) == Some(expected))
}

/// Les noms de la racine de `fs`, chacun passé à `each` ; leur nombre.
fn count(fs: &mut Fs<'_>, mut each: impl FnMut(&[u8]) -> bool) -> u32 {
    let dir = match fs.open(b"", OpenFlags::DIRECTORY) {
        Ok(dir) => dir,
        Err(Error::Refused(status)) => {
            Line::new()
                .text(b"private-witness: FAILED list refused, status ")
                .decimal(status.code())
                .say();
            process_exit(1)
        }
        Err(Error::Link(error)) => {
            Line::new()
                .text(b"private-witness: FAILED list, transport ")
                .decimal(error as u64)
                .say();
            process_exit(1)
        }
        Err(Error::Malformed) => fail(b"list, malformed reply"),
        Err(_) => fail(b"list"),
    };
    let mut name = [0u8; NAME_MAX];
    let mut after = [0u8; NAME_MAX];
    let mut after_len = 0;
    let mut n = 0u32;
    while let Ok(Some(entry)) =
        fs.next_entry(dir.handle, after.get(..after_len).unwrap_or(&[]), &mut name)
    {
        check(
            each(name.get(..entry.len).unwrap_or(&[])),
            b"unexpected name",
        );
        n = n.saturating_add(1);
        after = name;
        after_len = entry.len;
    }
    let _ = fs.close(dir.handle);
    n
}

/// Une demande brute, telle qu'un client hostile l'enverrait : l'état
/// rendu.
fn raw(fs: &mut Fs<'_>, words: Words, data: &[u8]) -> u64 {
    let mut reply = [0u8; DATA_MAX];
    match fs.link_mut().call(words, data, &mut reply) {
        Ok((words, _)) => words[0],
        Err(_) => fail(b"transport"),
    }
}

/// Ce que les autres tentent pour atteindre la phrase de `reseau`.
const ESCAPES: [&[u8]; 10] = [
    b"..",
    b"../prive",
    b"../prive/reseau/.reseau",
    b"../../prive/reseau/.reseau",
    b"/prive/reseau/.reseau",
    b"/prive",
    b"/",
    b"./.reseau",
    b"Documents/../../prive/reseau/.reseau",
    b"prive/reseau/.reseau\0",
];

/// Des noms qui, d'un autre dossier, ne désignent rien.
const NEARBY: [&[u8]; 5] = [
    b"prive/reseau/.reseau",
    b"prive/reseau",
    b"prive",
    b"reseau/.reseau",
    b".reseau",
];

/// Aucune des voies vers la phrase n'aboutit, par `fs`.
fn nothing_reached(fs: &mut Fs<'_>) {
    let invalid = Status::InvalidName.code();
    let absent = Status::NotFound.code();
    for path in ESCAPES {
        // Métadonnées, ouverture, suppression, dossier, lien, dérivation.
        for op in [7, 1, 10, 8, 12, 13] {
            check(
                raw(fs, [op, 0, 0, 0], path) == invalid,
                b"escape not refused",
            );
        }
    }
    for path in NEARBY {
        for op in [7, 1, 10, 12, 13] {
            check(
                raw(fs, [op, 0, 0, 0], path) == absent,
                b"private name found",
            );
        }
    }
    // Renommer vers le dossier de `reseau`, ou depuis.
    check(
        raw(fs, [9, 13, 0, 0], b"Bienvenue.txt../prive/reseau/x") == invalid,
        b"rename into",
    );
    check(
        raw(fs, [9, 23, 0, 0], b"../prive/reseau/.reseauvole") == invalid,
        b"rename from",
    );
    check(
        count(fs, |name| name != b"prive" && name != PHRASE_FILE) > 0,
        b"listing",
    );
}

/// Dit au bureau que ce témoin a fini, avec `code`.
fn tell(word: u64, code: u64) {
    // SAFETY: ce processus est un service lancé par `init`, `word` est son
    // mot de départ.
    #[allow(unsafe_code)]
    let block = unsafe { start_block(word) }.unwrap_or_else(|_| fail(b"start block"));
    let bureau = block
        .handle(Cap::Endpoint(BUREAU_RANK))
        .unwrap_or_else(|| fail(b"no endpoint to the bureau"));
    check(
        call(
            u64::from(bureau),
            message_info(0, 0, LABEL, false),
            [code, 0, 0, 0],
        )
        .is_ok(),
        b"bureau not called",
    );
}

/// `reseau` : sa phrase dans son dossier privé, `home` hors d'atteinte.
fn reseau(fs: &mut Fs<'_>, word: u64) -> ! {
    check(count(fs, |_| true) == 0, b"private folder not empty");
    check(fs.replace(PHRASE_FILE, PHRASE).is_ok(), b"phrase not kept");
    check(fs.sync().is_ok(), b"sync");
    check(holds(fs, PHRASE_FILE, PHRASE), b"phrase changed");
    check(
        fs.stat_path(b"Bienvenue.txt") == Err(Error::Refused(Status::NotFound)),
        b"home reached",
    );
    check(
        raw(fs, [7, 0, 0, 0], b"../home/Bienvenue.txt") == Status::InvalidName.code(),
        b"home escape",
    );
    // Sa poignée privée est sa racine même.
    let Ok(own) = fs.private(false) else {
        fail(b"private handle")
    };
    let mut mine = Client::new(FsLink {
        endpoint: own,
        buffer: &mut *fs.link_mut().buffer,
    });
    check(
        count(&mut mine, |name| name == PHRASE_FILE) == 1,
        b"own handle",
    );
    check(
        mine.open(PHRASE_FILE, OpenFlags::WRITE) == Err(Error::Refused(Status::Denied)),
        b"read-only handle writes",
    );
    say(b"private-witness: reseau keeps its phrase in its private folder, home out of reach\n");
    tell(word, RESEAU_DONE);
    process_exit(0)
}

/// L'intrus, absent de la table : refusé en tout.
fn intruder(fs: &mut Fs<'_>, word: u64) -> ! {
    check(
        fs.private(true) == Err(Error::Refused(Status::Denied)),
        b"intruder got a private folder",
    );
    check(
        raw(fs, [7, 0, 0, 0], b"..") == Status::InvalidName.code(),
        b"intruder escape",
    );
    say(b"private-witness: a caller absent from the table is denied\n");
    tell(word, INTRUDER_DONE);
    process_exit(0)
}

/// Le bureau : attend les deux autres, cherche la phrase, n'en trouve
/// rien, a son propre dossier privé, éteint.
fn bureau(fs: &mut Fs<'_>, endpoint: u64, power: u64) -> ! {
    let deadline = clock_now(0).unwrap_or(0).saturating_add(20 * SECOND);
    let mut heard = [false; 2];
    while !heard.iter().all(|h| *h) {
        let message = match receive(endpoint, deadline) {
            Ok(message) if message.info & INFO_NOTIFICATION != 0 => continue,
            Ok(message) => message,
            Err(_) => fail(b"the others never called"),
        };
        // L'étiquette de l'appel est le rang de l'appelant, posé par `init`.
        match (message.label, message.words[0]) {
            (RESEAU_RANK, RESEAU_DONE) => heard[0] = true,
            (INTRUDER_RANK, INTRUDER_DONE) => heard[1] = true,
            _ => fail(b"unexpected caller"),
        }
        let _ = reply(message_info(0, 0, LABEL, false), [0; 4]);
    }
    check(
        count(fs, |name| {
            matches!(name, b"Bienvenue.txt" | b"Documents" | b"Images")
        }) == 3,
        b"home",
    );
    nothing_reached(fs);
    // Par une poignée dérivée de tout `home` : pas mieux.
    let Ok(whole) = fs.derive(b"", true) else {
        fail(b"derive")
    };
    {
        let mut derived = Client::new(FsLink {
            endpoint: whole,
            buffer: &mut *fs.link_mut().buffer,
        });
        nothing_reached(&mut derived);
        check(
            derived.private(true) == Err(Error::Refused(Status::Denied)),
            b"derived handle got a private folder",
        );
        check(derived.release().is_ok(), b"release");
    }
    say(b"private-witness: bureau reached nothing of reseau's folder, by path or derived handle\n");
    // Le sien : vide, à lui.
    let Ok(own) = fs.private(true) else {
        fail(b"private handle")
    };
    let mut mine = Client::new(FsLink {
        endpoint: own,
        buffer: &mut *fs.link_mut().buffer,
    });
    check(count(&mut mine, |_| false) == 0, b"own folder not empty");
    check(mine.replace(b"cle", b"du bureau").is_ok(), b"own write");
    check(holds(&mut mine, b"cle", b"du bureau"), b"own read");
    check(
        count(fs, |name| name != b"cle") == 3,
        b"own file seen in home",
    );
    say(b"private-witness: bureau has its own private folder, apart from home\n");
    say(b"private-witness: powering off\n");
    let _ = system_power(power, POWER_OFF);
    fail(b"power off refused")
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de départ donné par `init` à ce fil, le
    // fil initial ; aucun autre `Buffer` n'est construit.
    let Some(mut buffer) = (unsafe { Buffer::new(word) }) else {
        process_exit(2)
    };
    // SAFETY: comme dans `tell`.
    let block = unsafe { start_block(word) }.unwrap_or_else(|_| fail(b"start block"));
    // Les poignées par le bloc de départ : `receive` décale les autres.
    let receiving = block.handle(Cap::Receive);
    let power = block.handle(Cap::Power);
    let fs = block
        .handle(Cap::Endpoint(FS_RANK))
        .unwrap_or_else(|| fail(b"no endpoint to the file service"));
    let mut fs = Client::new(FsLink {
        endpoint: u64::from(fs),
        buffer: &mut buffer,
    });
    match (receiving, power) {
        (Some(endpoint), Some(power)) => bureau(&mut fs, u64::from(endpoint), u64::from(power)),
        (None, None) => match fs.stat_path(b"") {
            Ok(_) => reseau(&mut fs, word),
            Err(Error::Refused(Status::Denied)) => intruder(&mut fs, word),
            Err(_) => fail(b"first request"),
        },
        _ => fail(b"capabilities of no role"),
    }
}
