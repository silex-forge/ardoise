//! Les poignées dérivées : un client en fabrique une bornée à un dossier
//! de son sous-arbre, en lecture seule s'il le veut, et la transmet ; elle
//! ne voit jamais plus que celle d'où elle vient, et y renoncer la retire
//! partout, avec ce qui en descend.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

mod common;

use ardoise_proto::{Client, DATA_MAX, OpenFlags, Status, Words};
use ardoise_serve::{CLIENTS_MAX, DERIVED, DERIVED_MAX, DERIVED_PER_ORIGIN};
use common::*;
use gres_essai::Rng;

/// Le monde des essais du service, où les poignées dérivées sont
/// fabriquées (le service sait les donner).
fn derivable() -> Shared {
    let server = world();
    server.borrow_mut().allow_derive(0);
    server
}

/// La poignée dérivée par `c` : l'étiquette que le service lui donne.
fn derive(c: &mut Client<Loop>, path: &[u8], write: bool) -> u64 {
    let tag = c.derive(path, write).unwrap();
    assert_ne!(tag & DERIVED, 0, "étiquette d'une poignée dérivée");
    tag
}

/// Les étiquettes que le service demande de révoquer, dans l'ordre.
fn revoked(server: &Shared) -> Vec<u64> {
    let mut s = server.borrow_mut();
    std::iter::from_fn(|| s.take_revoked()).collect()
}

#[test]
fn a_derived_handle_sees_only_its_directory() {
    let server = derivable();
    let mut one = client(&server, 1);
    let docs = derive(&mut one, b"docs", true);
    let mut child = client(&server, docs);
    assert_eq!(names(&mut child, b""), ["a.txt"]);
    assert_eq!(content(&mut child, b"a.txt"), b"a");
    // Ce qui est à côté, au-dessus ou ailleurs n'a pas de nom pour lui.
    refused(child.stat_path(b"lisezmoi.txt"), Status::NotFound);
    refused(child.stat_path(b"docs"), Status::NotFound);
    refused(child.stat_path(b"secret.txt"), Status::NotFound);
    // Il écrit dans son dossier ; le parent le voit à sa place.
    let h = child.open(b"neuf.txt", NEW).unwrap().handle;
    child.write(h, 0, b"de l'enfant").unwrap();
    child.close(h).unwrap();
    assert_eq!(content(&mut one, b"docs/neuf.txt"), b"de l'enfant");
    // Ses poignées de fichiers sont à lui seul.
    let mine = one.open(b"lisezmoi.txt", OpenFlags::READ).unwrap().handle;
    refused(child.stat(mine), Status::BadHandle);
}

#[test]
fn no_path_leaves_the_derived_directory() {
    let server = derivable();
    let mut one = client(&server, 1);
    let docs = derive(&mut one, b"docs", true);
    let mut out = [0; DATA_MAX];
    let mut raw =
        |words: Words, data: &[u8]| server.borrow_mut().serve(docs, words, data, 0, &mut out).0;
    for path in [
        b"..".as_slice(),
        b"../lisezmoi.txt",
        b"a.txt/..",
        b"../../autre/secret.txt",
        b"/lisezmoi.txt",
        b"/",
        b"./a.txt",
        b"a.txt/",
    ] {
        // Métadonnées, ouverture, suppression, dossier, lien, dérivation.
        for op in [7, 1, 10, 8, 12, 13] {
            assert_eq!(raw([op, 0, 0, 0], path), [8, 0, 0, 0], "{op} {path:?}");
        }
    }
    // Renommer vers le haut ou depuis le haut : refusé à la lecture.
    assert_eq!(raw([9, 5, 0, 0], b"a.txt../x"), [8, 0, 0, 0]);
    assert_eq!(raw([9, 2, 0, 0], b"..a.txt"), [8, 0, 0, 0]);
    let mut child = client(&server, docs);
    // Le client ne l'envoie même pas.
    assert_eq!(
        child.rename(b"a.txt", b"../vole.txt", false),
        Err(ardoise_proto::Error::Unsendable)
    );
    // Rien n'a bougé, ni dans le dossier ni à côté.
    assert_eq!(names(&mut one, b""), ["docs", "lisezmoi.txt"]);
    assert_eq!(names(&mut one, b"docs"), ["a.txt"]);
}

#[test]
fn a_derived_handle_is_never_wider_than_its_source() {
    let server = derivable();
    // Lecture seule d'une poignée en écriture : permis, et tenu.
    let mut one = client(&server, 1);
    let reader = derive(&mut one, b"", false);
    let mut reader = client(&server, reader);
    assert_eq!(content(&mut reader, b"lisezmoi.txt"), b"bonjour");
    refused(reader.open(b"lisezmoi.txt", RW), Status::Denied);
    refused(reader.make_dir(b"d"), Status::Denied);
    refused(reader.remove(b"docs/a.txt"), Status::Denied);
    refused(reader.rename(b"lisezmoi.txt", b"x", false), Status::Denied);
    // L'écriture d'une poignée en lecture seule : jamais, ni d'elle ni de
    // ce qui en descend, ni d'un client en lecture seule.
    refused(reader.derive(b"", true), Status::Denied);
    refused(reader.derive(b"docs", true), Status::Denied);
    let docs = derive(&mut reader, b"docs", false);
    let mut docs = client(&server, docs);
    refused(docs.derive(b"", true), Status::Denied);
    refused(docs.open(b"a.txt", RW), Status::Denied);
    refused(client(&server, 3).derive(b"", true), Status::Denied);
    // Une poignée dérivée d'une dérivée est bornée par les deux.
    let mut one = client(&server, 1);
    let docs = derive(&mut one, b"docs", true);
    let mut docs = client(&server, docs);
    docs.make_dir(b"sous").unwrap();
    let sous = derive(&mut docs, b"sous", true);
    let mut sous = client(&server, sous);
    assert!(names(&mut sous, b"").is_empty());
    refused(sous.stat_path(b"a.txt"), Status::NotFound);
}

#[test]
fn only_a_directory_is_derived() {
    let server = derivable();
    let mut one = client(&server, 1);
    refused(one.derive(b"lisezmoi.txt", false), Status::NotADirectory);
    refused(one.derive(b"absent", false), Status::NotFound);
    refused(one.derive(b"docs/a.txt/x", false), Status::NotADirectory);
    assert_eq!(server.borrow_mut().take_given(), None);
}

#[test]
fn an_unknown_derived_handle_is_denied_and_never_falls_back_to_others() {
    let server = derivable();
    server.borrow_mut().grant_others(b"", true).unwrap();
    // Une étiquette dérivée que le service n'a pas donnée : rien, même si
    // les appelants sans droit propre ont tout le volume.
    refused(client(&server, DERIVED | 5).stat_path(b""), Status::Denied);
    refused(client(&server, DERIVED).stat_path(b""), Status::Denied);
    // Un étranger y a droit par `grant_others` ; ce qu'il dérive en
    // descend.
    let mut stranger = client(&server, 77);
    let tag = derive(&mut stranger, b"home", false);
    assert_eq!(
        names(&mut client(&server, tag), b""),
        ["docs", "lisezmoi.txt"]
    );
}

#[test]
fn releasing_revokes_the_handle_and_what_descends_from_it() {
    let server = derivable();
    let mut one = client(&server, 1);
    let a = derive(&mut one, b"docs", true);
    let mut ca = client(&server, a);
    let b = derive(&mut ca, b"", false);
    let c = derive(&mut client(&server, b), b"", false);
    let other = derive(&mut one, b"", false);
    let opened = ca.open(b"a.txt", OpenFlags::READ).unwrap().handle;
    let kept = one.open(b"lisezmoi.txt", OpenFlags::READ).unwrap().handle;
    // Un appelant d'`init` n'a rien à quoi renoncer.
    refused(one.release(), Status::Denied);
    assert_eq!(revoked(&server), []);
    ca.release().unwrap();
    let mut gone = revoked(&server);
    gone.sort_unstable();
    assert_eq!(gone, [a, b, c]);
    for tag in [a, b, c] {
        refused(client(&server, tag).stat_path(b""), Status::Denied);
    }
    refused(ca.stat(opened), Status::Denied);
    // Ce qui n'en descend pas reste, poignées ouvertes comprises.
    assert_eq!(one.stat(kept).unwrap().size, 7);
    assert_eq!(
        names(&mut client(&server, other), b""),
        ["docs", "lisezmoi.txt"]
    );
    // Une étiquette n'est jamais redonnée.
    let again = derive(&mut one, b"docs", true);
    assert!(![a, b, c, other].contains(&again));
}

/// Chaque poignée dérivée vivante a sa session (0.21.7, constat A4 de
/// l'audit du 2026-12-24) : plus de détenteurs que `CLIENTS_MAX` ouvrent
/// tous, et y renoncer ferme ce que la poignée tenait.
#[test]
fn every_live_derived_handle_has_its_own_session() {
    let server = derivable();
    let mut one = client(&server, 1);
    let mut holders = Vec::new();
    for _ in 0..=CLIENTS_MAX {
        let tag = derive(&mut one, b"", false);
        let mut c = client(&server, tag);
        let h = c.open(b"lisezmoi.txt", OpenFlags::READ).unwrap().handle;
        holders.push((c, h));
    }
    let (first, h) = &mut holders[0];
    first.release().unwrap();
    refused(first.stat(*h), Status::Denied);
    refused(first.open(b"lisezmoi.txt", OpenFlags::READ), Status::Denied);
    // Les autres tiennent toujours les leurs.
    let (last, h) = &mut holders[CLIENTS_MAX];
    assert!(last.stat(*h).is_ok());
}

#[test]
fn derivations_are_bounded_per_origin_and_in_all() {
    let server = derivable();
    let mut one = client(&server, 1);
    let first = derive(&mut one, b"", true);
    // Ce qu'un appelant et ses descendants dérivent compte pour lui.
    let mut chain = client(&server, first);
    for _ in 1..DERIVED_PER_ORIGIN {
        derive(&mut chain, b"", true);
    }
    refused(one.derive(b"", true), Status::Limit);
    refused(chain.derive(b"", true), Status::Limit);
    // Les autres appelants n'en pâtissent pas.
    let mut two = client(&server, 2);
    derive(&mut two, b"", true);
    // Renoncer rend la place.
    chain.release().unwrap();
    assert_eq!(revoked(&server).len(), DERIVED_PER_ORIGIN);
    derive(&mut one, b"", true);
    // Chaque appelant nommé a sa réserve entière, quoi qu'aient pris les
    // autres (0.22.0, constat A9) ; en tout, jamais plus de DERIVED_MAX.
    let mut s = server.borrow_mut();
    let mut made = 2;
    for caller in 100u64.. {
        if s.grant(caller, b"", false).is_err() {
            break;
        }
        let mut out = [0; DATA_MAX];
        let mut own = 0;
        loop {
            let words = s.serve(caller, [13, 0, 0, 0], b"", 0, &mut out).0;
            if words == [17, 0, 0, 0] {
                break;
            }
            assert_eq!(words, [0, 1, 0, 0]);
            assert!(s.take_given().is_some());
            own += 1;
        }
        assert_eq!(own, DERIVED_PER_ORIGIN, "appelant {caller}");
        made += own;
    }
    assert!(made > 64 && made <= DERIVED_MAX, "{made}");
}

/// A9, l'autre côté (relecture de la 0.22.0 : aucun essai ne le voyait) :
/// les appelants sans nom, servis par le droit commun, se partagent **une**
/// réserve, si nombreux soient-ils. À eux tous ils ne font vivre que
/// `DERIVED_PER_ORIGIN` poignées dérivées, descendance comprise, et chaque
/// appelant nommé garde sa réserve entière. Comptée par appelant, la
/// réserve commune laisserait des inconnus prendre les 272 poignées.
#[test]
fn callers_without_a_name_share_one_reserve() {
    let server = derivable();
    server.borrow_mut().grant_others(b"home", true).unwrap();
    let mut tags = Vec::new();
    for caller in 200..240u64 {
        match client(&server, caller).derive(b"", false) {
            Ok(tag) => tags.push(tag),
            Err(e) => refused(Err::<(), _>(e), Status::Limit),
        }
    }
    assert_eq!(tags.len(), DERIVED_PER_ORIGIN);
    // Ce qui descend d'eux compte dans la même réserve.
    refused(client(&server, tags[0]).derive(b"", false), Status::Limit);
    // Les appelants nommés ont chacun la leur, entière.
    for caller in [1, 2] {
        let mut c = client(&server, caller);
        for _ in 0..DERIVED_PER_ORIGIN {
            derive(&mut c, b"", false);
        }
        refused(c.derive(b"", false), Status::Limit);
    }
    // Un inconnu qui renonce rend sa place à un autre inconnu.
    client(&server, tags[1]).release().unwrap();
    derive(&mut client(&server, 239), b"", false);
    refused(client(&server, 238).derive(b"", false), Status::Limit);
}

#[test]
fn a_service_that_cannot_give_handles_refuses_to_derive() {
    let server = world();
    refused(
        client(&server, 1).derive(b"docs", false),
        Status::Unsupported,
    );
    assert_eq!(server.borrow_mut().take_given(), None);
}

#[test]
fn a_handle_the_kernel_could_not_give_is_forgotten() {
    let server = derivable();
    let mut one = client(&server, 1);
    let tag = derive(&mut one, b"docs", true);
    let below = derive(&mut client(&server, tag), b"", false);
    server.borrow_mut().forget(tag);
    let mut gone = revoked(&server);
    gone.sort_unstable();
    assert_eq!(gone, [tag, below]);
    refused(client(&server, tag).stat_path(b""), Status::Denied);
}

/// Un chemin hostile : des noms tirés parmi ceux qui piègent (`..`, `.`,
/// vide, NUL, très long, absolu) ou, une fois sur deux, parmi des noms
/// valides, dont ceux d'à côté et d'au-dessus.
fn hostile_path(rng: &mut Rng) -> Vec<u8> {
    const VALID: [&[u8]; 8] = [
        b"a.txt",
        b"sous",
        b"lisezmoi.txt",
        b"docs",
        b"secret.txt",
        b"autre",
        b"home",
        b"x",
    ];
    const TRAPS: [&[u8]; 6] = [b"..", b".", b"", b"\0", b"\xff", b"a/../.."];
    let clean = rng.below(2) == 0;
    let mut path = Vec::new();
    if !clean && rng.below(4) == 0 {
        path.push(b'/');
    }
    for i in 0..rng.below(5) {
        if i > 0 {
            path.push(b'/');
        }
        if clean || rng.below(2) == 0 {
            path.extend_from_slice(rng.pick(&VALID));
        } else {
            path.extend_from_slice(rng.pick(&TRAPS));
        }
    }
    if rng.below(16) == 0 {
        path.resize(300, b'x');
    }
    path
}

#[test]
fn hostile_paths_from_a_derived_handle_never_reach_outside() {
    let server = derivable();
    let mut one = client(&server, 1);
    client(&server, 1).make_dir(b"docs/sous").unwrap();
    let docs = derive(&mut one, b"docs", true);
    let outside = |server: &Shared| {
        let mut one = client(server, 1);
        let mut two = client(server, 2);
        (
            names(&mut one, b""),
            content(&mut one, b"lisezmoi.txt"),
            names(&mut two, b""),
            content(&mut two, b"secret.txt"),
        )
    };
    let before = outside(&server);
    let mut rng = Rng::new(0xA4_5EC7);
    let cases = if cfg!(miri) { 300 } else { 20_000 };
    let mut done = 0;
    for _ in 0..cases {
        let op = rng.pick(&[1, 7, 8, 9, 10, 12, 13]);
        let mut data = hostile_path(&mut rng);
        let mut words: Words = [op, 0, 0, 0];
        match op {
            // Ouvrir : lecture, écriture, création, dossier.
            1 => words[1] = rng.pick(&[0, 16, 17, 8, 19, 49]),
            // Renommer : deux chemins bout à bout.
            9 => {
                words[1] = data.len() as u64;
                words[2] = rng.below(2);
                data.extend(hostile_path(&mut rng));
            }
            13 => words[1] = rng.below(2),
            _ => {}
        }
        data.truncate(DATA_MAX);
        let mut out = [0; DATA_MAX];
        let (reply, len) = server.borrow_mut().serve(docs, words, &data, 0, &mut out);
        // Arrivée jusqu'au volume : ni mal formée ni d'un nom invalide.
        done += u32::from(reply[0] != 1 && reply[0] != 8);
        // Jamais un octet d'à côté dans une réponse.
        let shown = &out[..len];
        assert!(
            !shown.windows(6).any(|w| w == b"secret" || w == b"bonjou"),
            "{words:?} {data:?}"
        );
        // Une poignée ouverte se referme ; une dérivée se garde (bornée).
        if op == 1 && reply[0] == 0 {
            let close = [2, reply[1], 0, 0];
            assert_eq!(
                server.borrow_mut().serve(docs, close, b"", 0, &mut out).0[0],
                0
            );
        }
        let _ = server.borrow_mut().take_given();
    }
    assert!(
        done > cases / 4,
        "{done} demandes jusqu'au volume seulement"
    );
    assert_eq!(outside(&server), before);
    // Le dossier lui-même est toujours là, sous son nom.
    assert!(names(&mut client(&server, 1), b"").contains(&"docs".to_string()));
}
