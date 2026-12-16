//! Témoin des poignées dérivées : un programme d'essai, jamais livré.
//!
//! ```text
//! caps = [endpoint:fs, boot-image, power, log+give]
//! ```
//!
//! Sa poignée vers `ardoised` vient d'`init`, sans `DUPLICATE` : il ne
//! peut pas la donner. Il pose `Documents/lettre.txt` et `secret.txt` dans
//! son sous-arbre, dérive de sa poignée une poignée bornée à `Documents`,
//! et lance `subtree-child` (de l'image de démarrage) avec cette seule
//! poignée, sous `/Documents` dans son espace de noms. L'enfant sorti
//! (code 0 : il n'a rien vu ni touché hors de `Documents`), le témoin
//! vérifie de son côté que rien n'a bougé hors de `Documents` et que le
//! fichier de l'enfant y est, renonce à la poignée dérivée (elle cesse de
//! répondre), puis éteint la machine.
#![no_std]
#![no_main]

use ardoise_proto::{Client, Error, NAME_MAX, OpenFlags};
use ardoise_rt::{Buffer, FsLink, Line, say};
use basalte_bootimg::Image;
use basalte_sys::spawn::{Command, Grant, Loader, Mount, Mounts};
use basalte_sys::start::{Cap, start_block};
use basalte_sys::{
    ACCESS_READ, CAUSE_EXITED, INIT_SELF, MAX_MAP_PAGES, POWER_OFF, PROCESS_DEAD, Rights,
    clock_now, cycle_counter, handle_close, handle_info, memory_map, notification_create,
    process_exit, process_status, system_power, wait,
};

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 36] = *b"ARDOISE-TEST-BUILD: subtree-witness\n";

/// Poignée de départ : l'appel vers le service, première de `caps`.
const FS: u64 = 2;

const PAGE: u64 = 4096;
const ME: u64 = INIT_SELF as u64;
const IMAGE_VA: u64 = 1 << 40;
const SCRATCH_VA: u64 = 2 << 40;
/// Quota de l'enfant, en pages : image, pile, blocs, tables.
const CHILD_QUOTA: u64 = 256;
const ENDED: u64 = 1;
const SECOND: u64 = 1_000_000_000;

const SECRET: &[u8] = b"secret.txt";
const SECRET_TEXT: &[u8] = b"du parent, jamais vu de l'enfant";
const LETTER: &[u8] = b"Documents/lettre.txt";
const LETTER_TEXT: &[u8] = b"pour l'enfant";
const MINE: &[u8] = b"Documents/de-l-enfant.txt";
const MINE_TEXT: &[u8] = b"ecrit par l'enfant";

type Fs<'a> = Client<FsLink<'a>>;

fn fail(why: &[u8]) -> ! {
    Line::new()
        .text(b"subtree-witness: FAILED ")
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

/// Les noms de `path`, chacun passé à `each` ; leur nombre.
fn count(fs: &mut Fs<'_>, path: &[u8], mut each: impl FnMut(&[u8]) -> bool) -> u32 {
    let Ok(dir) = fs.open(path, OpenFlags::DIRECTORY) else {
        fail(b"list")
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

/// L'image de démarrage, projetée en lecture.
fn boot_image(word: u64) -> Image<'static> {
    // SAFETY: ce processus est un service lancé par `init`, `word` est son
    // mot de départ.
    #[allow(unsafe_code)]
    let block = unsafe { start_block(word) }.unwrap_or_else(|_| fail(b"start block"));
    let boot = u64::from(
        block
            .handle(Cap::BootImage)
            .unwrap_or_else(|| fail(b"boot image")),
    );
    let pages = handle_info(boot, 0).map_or(0, |i| i.bytes / PAGE);
    let mut done = 0u64;
    while done < pages {
        let n = pages.saturating_sub(done).min(MAX_MAP_PAGES);
        let va = done.saturating_mul(PAGE).saturating_add(IMAGE_VA);
        check(
            memory_map(ME, boot, va, done, n, ACCESS_READ).is_ok(),
            b"boot image map",
        );
        done = done.saturating_add(n);
    }
    let len = usize::try_from(pages.saturating_mul(PAGE)).unwrap_or(0);
    // SAFETY: `pages` pages projetées en lecture seule à l'instant, jamais
    // retirées : l'image vit autant que le processus.
    #[allow(unsafe_code)]
    let bytes = unsafe { core::slice::from_raw_parts(IMAGE_VA as *const u8, len) };
    Image::parse(bytes).unwrap_or_else(|_| fail(b"boot image parse"))
}

/// La poignée de la capacité `cap` du manifeste.
fn own(word: u64, cap: Cap) -> u64 {
    // SAFETY: comme dans `boot_image`.
    #[allow(unsafe_code)]
    let block = unsafe { start_block(word) }.unwrap_or_else(|_| fail(b"start block"));
    u64::from(
        block
            .handle(cap)
            .unwrap_or_else(|| fail(b"capability missing")),
    )
}

/// Attend la fin de l'enfant, cinq secondes au plus.
fn wait_end(notif: u64) {
    let deadline = clock_now(0).unwrap_or(0).saturating_add(5 * SECOND);
    loop {
        match wait(notif, deadline) {
            Ok(bits) if bits & ENDED != 0 => return,
            Ok(_) => {}
            Err(_) => fail(b"child end not reported"),
        }
    }
}

/// Demandes chronométrées par poignée.
const ROUNDS: u64 = 2000;

/// Durée moyenne, en nanosecondes, d'une demande de métadonnées de la
/// racine par `fs`.
fn mean_ns(fs: &mut Fs<'_>) -> u64 {
    // Une première demande hors du compte (caches, poignée étiquetée).
    check(fs.stat_path(b"").is_ok(), b"stat");
    let start = clock_now(0).unwrap_or(0);
    for _ in 0..ROUNDS {
        check(fs.stat_path(b"").is_ok(), b"stat");
    }
    clock_now(0).unwrap_or(0).saturating_sub(start) / ROUNDS
}

/// L'aller-retour d'une demande, par la poignée d'`init` et par la
/// poignée dérivée : écrit au journal pour comparer les versions.
fn round_trips(fs: &mut Fs<'_>, derived: u64) {
    let by_init = mean_ns(fs);
    let mut other = Client::new(FsLink {
        endpoint: derived,
        buffer: &mut *fs.link_mut().buffer,
    });
    let by_derived = mean_ns(&mut other);
    Line::new()
        .text(b"subtree-witness: round trip, init handle ")
        .decimal(by_init)
        .text(b" ns, derived handle ")
        .decimal(by_derived)
        .text(b" ns")
        .say();
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de départ donné par `init` à ce fil, le
    // fil initial ; aucun autre `Buffer` n'est construit.
    let Some(mut buffer) = (unsafe { Buffer::new(word) }) else {
        process_exit(2)
    };
    // Le journal (`log+give` : donnable à l'enfant) et l'arrêt.
    let log = own(word, Cap::Log);
    let power = own(word, Cap::Power);
    let image = boot_image(word);
    let program = image
        .find("subtree-child")
        .map(|entry| image.bytes(&entry))
        .unwrap_or_else(|| fail(b"no subtree-child in the boot image"));
    let mut fs = Client::new(FsLink {
        endpoint: FS,
        buffer: &mut buffer,
    });

    // Le sous-arbre du témoin : `Documents` pour l'enfant, un secret à
    // côté.
    let _ = fs.make_dir(b"Documents");
    check(
        fs.replace(LETTER, LETTER_TEXT).is_ok() && fs.replace(SECRET, SECRET_TEXT).is_ok(),
        b"prepare",
    );
    let before = count(&mut fs, b"", |_| true);
    let documents_before = count(&mut fs, b"Documents", |name| name != b"de-l-enfant.txt");

    let Ok(documents) = fs.derive(b"Documents", true) else {
        fail(b"derive Documents")
    };
    let rights = handle_info(documents, 0).map_or(0, |i| i.word >> 8 & 0xFFFF);
    check(
        rights == u64::from(Rights::TAGGED.bits()),
        b"derived handle rights",
    );
    say(b"subtree-witness: handle bounded to Documents derived (send, duplicate, transfer)\n");
    round_trips(&mut fs, documents);

    let notif = notification_create().unwrap_or_else(|_| fail(b"notification"));
    // SAFETY: `SCRATCH_VA` (2 Tio) n'est projetée par rien d'autre dans ce
    // processus ; un seul fil, un seul chargeur.
    let mut loader = unsafe { Loader::new(SCRATCH_VA) };
    let random = cycle_counter();
    let send = u64::from((Rights::SEND | Rights::DUPLICATE).bits());
    let grants = [Grant {
        name: "log",
        handle: log,
        rights: u64::from(Rights::WRITE.bits()),
    }];
    let command = Command {
        image: program,
        quota: CHILD_QUOTA,
        // Une application, sous la bande du témoin (session).
        band: 3,
        end_notification: notif,
        end_bits: ENDED,
        grants: &grants,
        args: &["subtree-child"],
        env: &[],
        cwd: "/Documents",
        random: [random, random.rotate_left(32)],
    };
    // Sa propre poignée, venue d'`init` sans `DUPLICATE`, ne passe pas.
    let own = [Mount {
        prefix: "/",
        handle: FS,
        rights: u64::from(Rights::SEND.bits()),
    }];
    check(
        loader
            .spawn_in(
                &command,
                &Mounts {
                    inherit: false,
                    entries: &own,
                },
            )
            .is_err(),
        b"its own handle was given",
    );
    say(b"subtree-witness: its own handle from init cannot be given\n");

    let mounts = [Mount {
        prefix: "/Documents",
        handle: documents,
        rights: send,
    }];
    let child = loader
        .spawn_in(
            &command,
            &Mounts {
                inherit: false,
                entries: &mounts,
            },
        )
        .unwrap_or_else(|why| fail(why));
    wait_end(notif);
    // Sa fin est notifiée avant que son démontage, par pas, soit fini.
    let deadline = clock_now(0).unwrap_or(0).saturating_add(5 * SECOND);
    let status = loop {
        let status = process_status(child.process).unwrap_or_else(|_| fail(b"child status"));
        if status.state & 0xFF == PROCESS_DEAD {
            break status;
        }
        check(
            clock_now(0).unwrap_or(u64::MAX) < deadline,
            b"child not dead",
        );
        let _ = wait(
            notif,
            clock_now(0).unwrap_or(0).saturating_add(SECOND / 100),
        );
    };
    if status.state >> 8 & 0xFF != CAUSE_EXITED || status.code != 0 {
        Line::new()
            .text(b"subtree-witness: FAILED child ended with ")
            .decimal(status.code)
            .say();
        process_exit(1);
    }
    let _ = handle_close(child.process);
    say(b"subtree-witness: child saw only /Documents and exited 0\n");

    // De son côté : le secret intact, un seul nom de plus, dans Documents.
    check(holds(&mut fs, SECRET, SECRET_TEXT), b"secret changed");
    check(holds(&mut fs, LETTER, LETTER_TEXT), b"letter changed");
    check(holds(&mut fs, MINE, MINE_TEXT), b"child file missing");
    check(
        count(&mut fs, b"", |_| true) == before,
        b"names changed outside Documents",
    );
    check(
        count(&mut fs, b"Documents", |_| true) == documents_before.saturating_add(1),
        b"Documents content",
    );
    say(b"subtree-witness: outside Documents unchanged, the child's file inside\n");

    // Renoncer : la poignée dérivée, et toutes ses copies, cessent de
    // servir.
    let mut derived = Client::new(FsLink {
        endpoint: documents,
        buffer: &mut *fs.link_mut().buffer,
    });
    check(derived.release().is_ok(), b"release");
    check(
        matches!(derived.stat_path(b""), Err(Error::Link(_))),
        b"released handle still answers",
    );
    say(b"subtree-witness: derived handle released, it no longer answers\n");

    say(b"subtree-witness: powering off\n");
    let _ = system_power(power, POWER_OFF);
    fail(b"power off refused")
}
