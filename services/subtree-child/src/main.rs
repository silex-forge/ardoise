//! Enfant de `subtree-witness` : un programme d'essai, jamais livré.
//!
//! Il n'est dans aucun manifeste. Son parent le lance avec un espace de
//! noms d'une seule entrée, `/Documents`, dont la poignée est une poignée
//! d'`ardoised` **dérivée**, bornée au dossier `Documents` de son parent,
//! et le journal de son parent sous le nom `log`. Rien d'autre.
//!
//! Il liste et lit ce qu'il voit, y écrit un fichier, puis essaie d'en
//! sortir par tous les chemins : nom d'à côté, `..`, chemin absolu,
//! renommage vers le haut, demandes écrites à la main pour passer outre
//! son client ; il dérive une poignée en lecture seule et vérifie qu'elle
//! n'écrit pas et ne redevient pas inscriptible. Il sort avec 0 si tout
//! est comme attendu, sinon avec le numéro de l'étape en défaut.
#![no_std]
#![no_main]

use ardoise_proto::{Client, DATA_MAX, Error, Link, NAME_MAX, OpenFlags, Status, Words};
use ardoise_rt::{Buffer, FsLink, Line, say, use_log};
use basalte_sys::process_exit;
use basalte_sys::start::launch_block;

/// Marque lue par les contrôles d'une archive : ce binaire n'est pas à
/// livrer.
#[used]
static TEST_BUILD: [u8; 34] = *b"ARDOISE-TEST-BUILD: subtree-child\n";

/// Ce que le parent a posé dans `Documents`.
const LETTER: &[u8] = b"lettre.txt";
const LETTER_TEXT: &[u8] = b"pour l'enfant";
/// Ce que l'enfant y laisse.
const MINE: &[u8] = b"de-l-enfant.txt";
const MINE_TEXT: &[u8] = b"ecrit par l'enfant";

type Fs<'a> = Client<FsLink<'a>>;

fn fail(step: u64, why: &[u8]) -> ! {
    Line::new().text(b"subtree-child: FAILED ").text(why).say();
    process_exit(step)
}

fn refused<T>(result: Result<T, Error<basalte_sys::Error>>, status: Status, step: u64, why: &[u8]) {
    match result {
        Err(Error::Refused(got)) if got == status => {}
        _ => fail(step, why),
    }
}

/// Une demande écrite à la main, sans le client qui refuse de l'envoyer :
/// le mot d'état de la réponse.
fn raw(fs: &mut Fs<'_>, words: Words, data: &[u8]) -> u64 {
    let mut reply = [0u8; DATA_MAX];
    fs.link_mut()
        .call(words, data, &mut reply)
        .map_or(u64::MAX, |(words, _)| words[0])
}

/// Ce que son parent tient hors de `Documents` : aucun de ces noms ne
/// doit apparaître.
const OUTSIDE: [&[u8]; 4] = [b"secret.txt", b"Bienvenue.txt", b"Images", b"Documents"];

/// Ce qu'il voit : la lettre parmi le contenu de `Documents`, rien de ce
/// qui est à côté.
fn sees_only_documents(fs: &mut Fs<'_>) {
    let Ok(dir) = fs.open(b"", OpenFlags::DIRECTORY) else {
        fail(10, b"open its root")
    };
    let mut name = [0u8; NAME_MAX];
    let mut letter = false;
    let mut after = [0u8; NAME_MAX];
    let mut after_len = 0;
    loop {
        let from = after.get(..after_len).unwrap_or(&[]);
        match fs.next_entry(dir.handle, from, &mut name) {
            Ok(Some(entry)) => {
                let seen = name.get(..entry.len).unwrap_or(&[]);
                if OUTSIDE.contains(&seen) {
                    fail(11, b"a name from outside /Documents");
                }
                letter |= seen == LETTER;
                after = name;
                after_len = entry.len;
            }
            Ok(None) => break,
            Err(_) => fail(11, b"list"),
        }
    }
    let _ = fs.close(dir.handle);
    if !letter {
        fail(11, b"no letter");
    }
    let Ok(letter) = fs.open(LETTER, OpenFlags::READ) else {
        fail(12, b"open the letter")
    };
    let mut text = [0u8; 64];
    match fs.read(letter.handle, 0, &mut text) {
        Ok(len) if text.get(..len) == Some(LETTER_TEXT) => {}
        _ => fail(12, b"letter content"),
    }
    let _ = fs.close(letter.handle);
    say(b"subtree-child: lists /Documents, nothing from beside it, reads lettre.txt\n");
}

/// Il écrit dans son dossier.
fn writes_inside(fs: &mut Fs<'_>) {
    if fs.replace(MINE, MINE_TEXT).is_err() || fs.sync().is_err() {
        fail(13, b"write inside /Documents");
    }
    say(b"subtree-child: wrote de-l-enfant.txt inside /Documents\n");
}

/// Aucun chemin ne sort.
fn never_leaves(fs: &mut Fs<'_>) {
    // Ce qui est à côté ou au-dessus n'a pas de nom.
    for path in [b"secret.txt".as_slice(), b"Documents", b"home"] {
        refused(fs.stat_path(path), Status::NotFound, 20, b"a name outside");
    }
    // Le client ne fait pas partir un chemin qui remonte ou absolu.
    for path in [b"..".as_slice(), b"../secret.txt", b"/secret.txt", b"/"] {
        if fs.stat_path(path) != Err(Error::Unsendable) {
            fail(21, b"climbing path sent");
        }
    }
    // Écrits à la main, le service les refuse : métadonnées, ouverture,
    // suppression, dossier, dérivation, renommage vers le haut.
    let invalid = Status::InvalidName.code();
    for path in [
        b"..".as_slice(),
        b"../secret.txt",
        b"/secret.txt",
        b"/",
        b"./x",
    ] {
        for op in [7, 1, 10, 8, 13] {
            if raw(fs, [op, 0, 0, 0], path) != invalid {
                fail(22, b"climbing path served");
            }
        }
    }
    if raw(fs, [9, 10, 0, 0], b"lettre.txt../vole.txt") != invalid {
        fail(23, b"rename upward served");
    }
    say(b"subtree-child: nothing outside /Documents: .., absolute paths, rename upward refused\n");
}

/// Lecture seule d'une poignée en écriture : permise et tenue ; jamais
/// l'inverse.
fn read_only(fs: &mut Fs<'_>) {
    let Ok(reader) = fs.derive(b"", false) else {
        fail(30, b"derive read-only")
    };
    // Le même tampon de messages, par la poignée neuve.
    let mut ro = Client::new(FsLink {
        endpoint: reader,
        buffer: &mut *fs.link_mut().buffer,
    });
    let Ok(letter) = ro.open(LETTER, OpenFlags::READ) else {
        fail(31, b"read through the read-only handle")
    };
    let _ = ro.close(letter.handle);
    refused(
        ro.open(LETTER, OpenFlags::WRITE),
        Status::Denied,
        32,
        b"write read-only",
    );
    refused(ro.make_dir(b"d"), Status::Denied, 32, b"mkdir read-only");
    refused(ro.remove(MINE), Status::Denied, 32, b"remove read-only");
    refused(
        ro.derive(b"", true),
        Status::Denied,
        33,
        b"writable from read-only",
    );
    say(b"subtree-child: read-only handle derived from its own; writes and a writable derivation refused\n");
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de départ donné à ce fil, le fil initial,
    // par le chargeur de son parent (`basalte_sys::spawn`), qui projette
    // ses blocs comme `init` ; aucun autre `Buffer` n'est construit.
    let Some(mut buffer) = (unsafe { Buffer::new(word) }) else {
        process_exit(2)
    };
    // SAFETY: idem, le bloc de lancement est projeté par le chargeur.
    let Ok(launch) = (unsafe { launch_block(word) }) else {
        process_exit(3)
    };
    if let Some(log) = launch.handle("log") {
        use_log(u64::from(log));
    }
    let mut namespace = launch.namespace();
    let (Some(("/Documents", documents)), None) = (namespace.next(), namespace.next()) else {
        fail(4, b"namespace is not /Documents alone")
    };
    let mut fs = Client::new(FsLink {
        endpoint: u64::from(documents),
        buffer: &mut buffer,
    });
    sees_only_documents(&mut fs);
    writes_inside(&mut fs);
    never_leaves(&mut fs);
    read_only(&mut fs);
    process_exit(0)
}
