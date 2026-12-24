//! Témoin du chiffrement au repos d'`ardoised` sur la partition d'essai :
//! un programme d'essai, jamais livré.
//!
//! La table des clients le fait client `prive` et client des clés
//! (`prive+cles`) : sa racine est son dossier privé, et lui seul parle de
//! clés. Le manifeste lui donne d'appeler le service et d'éteindre la
//! machine :
//!
//! ```text
//! caps = [endpoint:fs, power, log]
//! ```
//!
//! - **Volume en clair** (premier démarrage) : il active le chiffrement
//!   (la partition est reformatée), reçoit la clé de secours sans jamais
//!   l'écrire au journal, écrit dans son dossier privé, désormais chiffré,
//!   un fichier en ligne et un fichier d'étendues, valide, et éteint.
//! - **Volume verrouillé** (démarrage suivant) : la lecture est refusée,
//!   une mauvaise phrase aussi ; la bonne déverrouille, les deux fichiers
//!   sont relus à l'octet ; il change la phrase, reverrouille, rouvre par
//!   la nouvelle, relit, et éteint. L'hôte relit ensuite la partition avec
//!   la nouvelle phrase.
//!
//! Les phrases sont publiques : ce sont celles d'un essai.
#![no_std]
#![no_main]

use ardoise_proto::{Client, Error, KeyState, Old, OpenFlags, RECOVERY_LEN, Status};
use ardoise_rt::{Buffer, FsLink, Line, say};
use basalte_sys::{Error as SysError, POWER_OFF, process_exit, system_power};

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 33] = *b"ARDOISE-TEST-BUILD: keys-witness\n";

/// Poignées de départ, dans l'ordre du manifeste.
const FS: u64 = 2;
const POWER: u64 = 3;

/// Phrases d'essai, publiques.
const PHRASE: &[u8] = b"phrase d'essai du scenario chiffre";
const NEW_PHRASE: &[u8] = b"nouvelle phrase d'essai du scenario";
const WRONG: &[u8] = b"mauvaise phrase";

/// Les deux fichiers : en ligne, et en étendues.
const SMALL: &[u8] = b".reseau";
const SMALL_LEN: usize = 600;
const LARGE: &[u8] = b"grand.bin";
const LARGE_LEN: usize = 20_000;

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

/// Exige le refus `status`.
fn refused<T>(result: Result<T, Failure>, status: Status, why: &[u8]) {
    if !matches!(result, Err(Error::Refused(s)) if s == status) {
        fail(why);
    }
}

/// Octet `i` du fichier `seed` : le même que calcule le scénario sur
/// l'hôte.
fn byte(seed: usize, i: usize) -> u8 {
    u8::try_from(
        i.wrapping_mul(197)
            .wrapping_add(seed.wrapping_mul(41))
            .wrapping_add(i >> 7)
            % 251,
    )
    .unwrap_or(0)
}

fn write(fs: &mut Fs<'_>, path: &[u8], seed: usize, len: usize) {
    let mut data = [0u8; LARGE_LEN];
    let Some(content) = data.get_mut(..len) else {
        fail(b"length")
    };
    for (i, b) in content.iter_mut().enumerate() {
        *b = byte(seed, i);
    }
    let flags = OpenFlags::WRITE
        .union(OpenFlags::CREATE)
        .union(OpenFlags::EXCLUSIVE);
    let file = need(fs.open(path, flags), b"create").handle;
    // Par morceaux d'un message au plus.
    for (k, piece) in content.chunks(ardoise_proto::DATA_MAX).enumerate() {
        let at = u64::try_from(k.saturating_mul(ardoise_proto::DATA_MAX)).unwrap_or(0);
        need(fs.write(file, at, piece), b"write");
    }
    need(fs.close(file), b"close written");
}

/// Relit `path` à l'octet, ou rend le refus.
fn read(fs: &mut Fs<'_>, path: &[u8], seed: usize, len: usize) -> Result<(), Failure> {
    let opened = fs.open(path, OpenFlags::READ)?;
    if opened.size != u64::try_from(len).unwrap_or(0) {
        fail(b"size differs");
    }
    let mut data = [0u8; LARGE_LEN];
    let Some(into) = data.get_mut(..len) else {
        fail(b"length")
    };
    let mut done = 0;
    while done < len {
        let Some(rest) = into.get_mut(done..) else {
            break;
        };
        let at = u64::try_from(done).unwrap_or(0);
        match fs.read(opened.handle, at, rest) {
            Ok(0) => fail(b"short read"),
            Ok(n) => done = done.saturating_add(n),
            Err(e) => {
                need(fs.close(opened.handle), b"close");
                return Err(e);
            }
        }
    }
    need(fs.close(opened.handle), b"close");
    if into.iter().enumerate().any(|(i, b)| *b != byte(seed, i)) {
        fail(b"content differs");
    }
    Ok(())
}

fn read_both(fs: &mut Fs<'_>) {
    need(read(fs, SMALL, 1, SMALL_LEN), b"read small");
    need(read(fs, LARGE, 2, LARGE_LEN), b"read large");
}

fn power_off() -> ! {
    say(b"witness: powering off\n");
    let _ = system_power(POWER, POWER_OFF);
    fail(b"power off refused")
}

fn first_boot(fs: &mut Fs<'_>) -> ! {
    say(b"witness: clear volume, activating encryption\n");
    let key: [u8; RECOVERY_LEN] = need(fs.activate(PHRASE), b"activate");
    // La clé de secours se montre une fois à l'utilisateur, jamais au
    // journal : ici, seule sa forme est dite.
    if key.iter().all(|b| *b == 0) {
        fail(b"recovery key empty");
    }
    Line::new()
        .text(b"witness: activated, recovery key of ")
        .decimal(RECOVERY_LEN as u64)
        .text(b" bytes received, not logged")
        .say();
    if need(fs.key_state(), b"key state") != KeyState::Unlocked {
        fail(b"not unlocked after activation");
    }
    write(fs, SMALL, 1, SMALL_LEN);
    write(fs, LARGE, 2, LARGE_LEN);
    let generation = need(fs.sync(), b"sync");
    Line::new()
        .text(b"witness: private files written encrypted, synced generation ")
        .decimal(generation)
        .say();
    read_both(fs);
    power_off()
}

fn locked_boot(fs: &mut Fs<'_>) -> ! {
    refused(
        read(fs, SMALL, 1, SMALL_LEN),
        Status::Locked,
        b"locked read",
    );
    refused(
        read(fs, LARGE, 2, LARGE_LEN),
        Status::Locked,
        b"locked read",
    );
    say(b"witness: locked, encrypted content refused\n");
    refused(fs.unlock(false, WRONG), Status::BadSecret, b"wrong phrase");
    refused(
        fs.unlock(true, &[0; RECOVERY_LEN]),
        Status::BadSecret,
        b"wrong recovery key",
    );
    say(b"witness: wrong phrase and wrong recovery key refused\n");
    need(fs.unlock(false, PHRASE), b"unlock");
    read_both(fs);
    say(b"witness: unlocked by the phrase, both files identical\n");
    // Faite, et l'ancienne phrase effacée du disque (0.22.0) : sur un
    // disque qui ne refuse rien, rien de moins.
    if need(fs.change_passphrase(PHRASE, NEW_PHRASE), b"change phrase") != Old::Erased {
        say(b"witness: FAILED the old phrase was not erased from the disk\n");
        power_off();
    }
    need(fs.lock(), b"lock");
    refused(fs.unlock(false, PHRASE), Status::BadSecret, b"old phrase");
    need(fs.unlock(false, NEW_PHRASE), b"unlock new");
    read_both(fs);
    say(b"witness: phrase changed, old one refused, new one opens\n");
    power_off()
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
    match need(fs.key_state(), b"key state") {
        KeyState::Clear => first_boot(&mut fs),
        KeyState::Locked => locked_boot(&mut fs),
        KeyState::Unlocked => fail(b"unlocked at boot"),
    }
}
