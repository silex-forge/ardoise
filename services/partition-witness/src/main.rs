//! Témoin d'`ardoised` sur la partition d'essai : un programme d'essai,
//! jamais livré.
//!
//! Le manifeste lui donne le droit d'appeler le service et d'éteindre la
//! machine :
//!
//! ```text
//! caps = [endpoint:fs, power, log]
//! ```
//!
//! À chaque démarrage, il relit d'abord ce que les vies d'avant ont
//! validé : `persistant.txt` (6 000 octets connus), comparé à l'octet, et
//! `rafale.bin`, qui doit être tout entier le contenu d'un tour. Puis :
//!
//! - sans `persistant.txt` (premier démarrage), il l'écrit, valide, et
//!   éteint la machine par l'ACPI ;
//! - avec, il remplace `rafale.bin` tour après tour, chaque tour validé
//!   (un tour sur quelques-uns dit au journal, qui est borné en débit),
//!   sans fin : le scénario tue la machine au milieu d'écritures, et la vie
//!   suivante relit un tour entier, au moins le dernier dit.
#![no_std]
#![no_main]

use ardoise_proto::{Client, Error, OpenFlags, Status};
use ardoise_rt::{Buffer, FsLink, Line, say};
use basalte_sys::{Error as SysError, POWER_OFF, clock_now, process_exit, system_power};

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 38] = *b"ARDOISE-TEST-BUILD: partition-witness\n";

/// Poignées de départ, dans l'ordre du manifeste.
const FS: u64 = 2;
const POWER: u64 = 3;

const PERSISTENT: &[u8] = b"persistant.txt";
const PERSISTENT_LEN: usize = 6000;
const BURST: &[u8] = b"rafale.bin";
/// Écart entre deux tours dits au journal.
const SAY_EVERY_NS: u64 = 200_000_000;
/// Plus grand contenu d'un tour : en-tête et corps.
const BURST_MAX: usize = 8 + 8000;

type Fs<'a> = Client<FsLink<'a>>;
type Failure = Error<SysError>;

fn fail(why: &[u8]) -> ! {
    Line::new().text(b"witness: FAILED ").text(why).say();
    process_exit(1)
}

fn need<T>(result: Result<T, Failure>, why: &[u8]) -> T {
    match result {
        Ok(value) => value,
        Err(Error::Refused(status)) => {
            Line::new()
                .text(b"witness: FAILED ")
                .text(why)
                .text(b" refused ")
                .decimal(status.code())
                .say();
            process_exit(1)
        }
        Err(_) => fail(why),
    }
}

/// Octet `i` de `persistant.txt`.
fn persistent(i: usize) -> u8 {
    u8::try_from(i.wrapping_mul(13).wrapping_add(i >> 8) % 251).unwrap_or(0)
}

/// Longueur du corps du tour `round` : elle change d'un tour à l'autre.
fn burst_len(round: u64) -> usize {
    usize::try_from(round % 8)
        .unwrap_or(0)
        .saturating_mul(1000)
        .saturating_add(1000)
}

/// Octet `i` du corps du tour `round`.
fn burst(round: u64, i: usize) -> u8 {
    let i = u64::try_from(i).unwrap_or(0);
    u8::try_from(i.wrapping_mul(31).wrapping_add(round.wrapping_mul(97)) % 253).unwrap_or(0)
}

/// Lit tout `path` dans `buf` : sa taille, ou `None` s'il n'existe pas.
fn read_all(fs: &mut Fs<'_>, path: &[u8], buf: &mut [u8]) -> Option<usize> {
    let opened = match fs.open(path, OpenFlags::READ) {
        Ok(opened) => opened,
        Err(Error::Refused(Status::NotFound)) => return None,
        other => {
            need(other, b"open");
            return None;
        }
    };
    let size = usize::try_from(opened.size).unwrap_or(usize::MAX);
    let Some(into) = buf.get_mut(..size) else {
        fail(b"file larger than expected")
    };
    let count = need(fs.read(opened.handle, 0, into), b"read");
    need(fs.close(opened.handle), b"close");
    if count != size {
        fail(b"short read");
    }
    Some(size)
}

/// Relit `persistant.txt` : vrai s'il existe, identique à l'octet.
fn check_persistent(fs: &mut Fs<'_>) -> bool {
    let mut buf = [0u8; PERSISTENT_LEN];
    let Some(size) = read_all(fs, PERSISTENT, &mut buf) else {
        say(b"witness: no persistent file, first boot\n");
        return false;
    };
    let same = size == PERSISTENT_LEN && buf.iter().enumerate().all(|(i, b)| *b == persistent(i));
    if !same {
        fail(b"persistent file differs");
    }
    Line::new()
        .text(b"witness: persistant.txt read back, ")
        .decimal(PERSISTENT_LEN as u64)
        .text(b" bytes, identical")
        .say();
    true
}

/// Relit `rafale.bin` : le tour qu'il porte, s'il est entier.
fn check_burst(fs: &mut Fs<'_>) -> u64 {
    let mut buf = [0u8; BURST_MAX];
    let Some(size) = read_all(fs, BURST, &mut buf) else {
        say(b"witness: no burst file yet\n");
        return 0;
    };
    let Some(round) = buf
        .get(..8)
        .and_then(|head| head.try_into().ok())
        .map(u64::from_le_bytes)
    else {
        fail(b"burst file without header")
    };
    let whole = size == burst_len(round).saturating_add(8)
        && buf
            .get(8..size)
            .is_some_and(|body| body.iter().enumerate().all(|(i, b)| *b == burst(round, i)));
    if !whole {
        fail(b"burst file torn");
    }
    Line::new()
        .text(b"witness: rafale.bin intact, round ")
        .decimal(round)
        .say();
    round
}

fn write_persistent(fs: &mut Fs<'_>) -> ! {
    let mut data = [0u8; PERSISTENT_LEN];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = persistent(i);
    }
    let flags = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    let file = need(fs.open(PERSISTENT, flags), b"create").handle;
    need(fs.write(file, 0, &data), b"write");
    need(fs.close(file), b"close written");
    let generation = need(fs.sync(), b"sync");
    Line::new()
        .text(b"witness: wrote ")
        .decimal(PERSISTENT_LEN as u64)
        .text(b" bytes to persistant.txt, synced generation ")
        .decimal(generation)
        .say();
    say(b"witness: powering off\n");
    let why = system_power(POWER, POWER_OFF);
    let _ = why;
    fail(b"power off refused")
}

/// Remplace `rafale.bin` tour après tour, sans fin.
fn bursts(fs: &mut Fs<'_>, mut round: u64) -> ! {
    let mut data = [0u8; BURST_MAX];
    let mut said = 0u64;
    loop {
        round = round.wrapping_add(1);
        let len = burst_len(round).saturating_add(8);
        let Some(content) = data.get_mut(..len) else {
            fail(b"burst length")
        };
        let (head, body) = content.split_at_mut(8);
        head.copy_from_slice(&round.to_le_bytes());
        for (i, byte) in body.iter_mut().enumerate() {
            *byte = burst(round, i);
        }
        need(fs.replace(BURST, content), b"replace");
        let generation = need(fs.sync(), b"sync burst");
        // Dit au plus cinq fois par seconde : le journal est borné en débit
        // et perdrait des lignes ; un tour dit est un tour validé.
        let now = clock_now(0).unwrap_or(0);
        if now.saturating_sub(said) >= SAY_EVERY_NS {
            said = now;
            Line::new()
                .text(b"witness: burst round ")
                .decimal(round)
                .text(b" synced generation ")
                .decimal(generation)
                .say();
        }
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
    let found = check_persistent(&mut fs);
    let round = check_burst(&mut fs);
    if !found {
        write_persistent(&mut fs);
    }
    bursts(&mut fs, round)
}
