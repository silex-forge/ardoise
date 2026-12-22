//! Le client face à un faux transport : ce qu'il envoie, ce qu'il rend, et
//! ce qu'il refuse d'un service défaillant ou hostile.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use std::collections::VecDeque;

use ardoise_proto::{
    Client, DATA_MAX, Entry, Error, Handle, Kind, Link, Metadata, NAME_MAX, OpenFlags, Opened,
    REPLACE_PATH_MAX, REPLACE_SUFFIX, Status, Words,
};

/// Transport scénarisé : réponses dans l'ordre, demandes consignées.
#[derive(Default)]
struct Fake {
    replies: VecDeque<Result<(Words, Vec<u8>), u8>>,
    sent: Vec<(Words, Vec<u8>)>,
    /// Longueur annoncée à la place de la vraie (réponse menteuse).
    lie: Option<usize>,
    /// Poignée du noyau que porte la prochaine réponse.
    given: Option<u64>,
    /// Demandes parties en acceptant une poignée.
    taking: Vec<bool>,
    /// Poignées reçues que le client a rendues au transport pour les
    /// fermer.
    discarded: Vec<u64>,
}

impl Link for Fake {
    type Error = u8;

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), u8> {
        self.sent.push((words, data.to_vec()));
        let (words, bytes) = self.replies.pop_front().expect("réponse scénarisée")?;
        reply[..bytes.len()].copy_from_slice(&bytes);
        Ok((words, self.lie.unwrap_or(bytes.len())))
    }

    fn call_taking(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize, Option<u64>), u8> {
        let (words, len) = self.call(words, data, reply)?;
        self.taking.push(true);
        Ok((words, len, self.given.take()))
    }

    fn discard(&mut self, handle: u64) {
        self.discarded.push(handle);
    }
}

fn client(replies: &[(Words, &[u8])]) -> Client<Fake> {
    Client::new(Fake {
        replies: replies
            .iter()
            .map(|(words, data)| Ok((*words, data.to_vec())))
            .collect(),
        ..Fake::default()
    })
}

fn sent(client: &mut Client<Fake>) -> Vec<(Words, Vec<u8>)> {
    std::mem::take(&mut client.link_mut().sent)
}

fn h(raw: u32) -> Handle {
    Handle::new(raw).unwrap()
}

const FILE: Metadata = Metadata {
    kind: Kind::File,
    size: 5,
    created: None,
    modified: Some(9),
};

#[test]
fn open_sends_the_path_and_returns_the_handle() {
    let mut c = client(&[([0, 7, 1, 12], b"")]);
    let flags = OpenFlags::WRITE.union(OpenFlags::CREATE);
    assert_eq!(
        c.open(b"notes/a.txt", flags),
        Ok(Opened {
            handle: h(7),
            kind: Kind::File,
            size: 12
        })
    );
    assert_eq!(sent(&mut c), [([1, 17, 0, 0], b"notes/a.txt".to_vec())]);

    let mut c = client(&[([0, 2, 2, 3], b"")]);
    let opened = c.open(b"", OpenFlags::DIRECTORY).unwrap();
    assert_eq!((opened.kind, opened.size), (Kind::Directory, 3));
    assert_eq!(sent(&mut c), [([1, 8, 0, 0], vec![])]);
}

#[test]
fn an_object_of_the_wrong_kind_is_not_accepted() {
    // Un dossier rendu pour un fichier, et l'inverse.
    let mut c = client(&[([0, 7, 2, 0], b""), ([0, 7, 1, 0], b"")]);
    assert_eq!(c.open(b"a", OpenFlags::READ), Err(Error::Malformed));
    assert_eq!(c.open(b"a", OpenFlags::DIRECTORY), Err(Error::Malformed));
}

#[test]
fn a_refusal_a_dead_link_and_a_bad_reply_are_told_apart() {
    let mut c = client(&[([3, 0, 0, 0], b"")]);
    assert_eq!(
        c.open(b"a", OpenFlags::READ),
        Err(Error::Refused(Status::NotFound))
    );

    let mut c = client(&[]);
    c.link_mut().replies.push_back(Err(42));
    assert_eq!(c.sync(), Err(Error::Link(42)));

    // État inconnu, refus qui porte autre chose, forme d'une autre réponse.
    let mut c = client(&[
        ([99, 0, 0, 0], b""),
        ([3, 1, 0, 0], b""),
        ([0, 1, 1, 0], b""),
    ]);
    assert_eq!(c.sync(), Err(Error::Malformed));
    assert_eq!(c.sync(), Err(Error::Malformed));
    assert_eq!(c.close(h(1)), Err(Error::Malformed));

    // Longueur annoncée au-delà d'un message.
    let mut c = client(&[([0, 257, 0, 0], b"")]);
    c.link_mut().lie = Some(DATA_MAX + 1);
    let mut buf = [0; 300];
    assert_eq!(c.read(h(1), 0, &mut buf), Err(Error::Malformed));
}

#[test]
fn an_unsendable_request_never_leaves() {
    let mut c = client(&[]);
    let long = [b'a'; 256];
    assert_eq!(c.open(b"../a", OpenFlags::READ), Err(Error::Unsendable));
    assert_eq!(c.open(b"/a", OpenFlags::READ), Err(Error::Unsendable));
    assert_eq!(c.open(&long, OpenFlags::READ), Err(Error::Unsendable));
    assert_eq!(c.open(b"a", OpenFlags::CREATE), Err(Error::Unsendable));
    assert_eq!(c.stat_path(b"a//b"), Err(Error::Unsendable));
    assert_eq!(c.make_dir(b""), Err(Error::Unsendable));
    assert_eq!(c.remove(b"."), Err(Error::Unsendable));
    assert_eq!(c.rename(b"a", b"..", false), Err(Error::Unsendable));
    let mut name = [0; NAME_MAX];
    assert_eq!(
        c.next_entry(h(1), b"a/b", &mut name),
        Err(Error::Unsendable)
    );
    let mut buf = [0; 16];
    assert_eq!(
        c.read(h(1), u64::MAX - 15, &mut buf),
        Err(Error::Unsendable)
    );
    assert_eq!(c.write(h(1), u64::MAX, b"x"), Err(Error::Unsendable));
    assert!(sent(&mut c).is_empty());
}

#[test]
fn a_long_read_is_cut_into_messages() {
    let a = [b'a'; 256];
    let b = [b'b'; 256];
    let mut c = client(&[
        ([0, 256, 0, 0], &a),
        ([0, 256, 0, 0], &b),
        ([0, 88, 0, 0], &a[..88]),
    ]);
    let mut buf = [0; 600];
    assert_eq!(c.read(h(4), 1000, &mut buf), Ok(600));
    assert_eq!(&buf[..256], &a);
    assert_eq!(&buf[256..512], &b);
    assert_eq!(&buf[512..], &a[..88]);
    assert_eq!(
        sent(&mut c),
        [
            ([3, 4, 1000, 256], vec![]),
            ([3, 4, 1256, 256], vec![]),
            ([3, 4, 1512, 88], vec![]),
        ]
    );
}

#[test]
fn a_short_read_is_the_end_of_the_file() {
    let a = [b'a'; 256];
    let mut c = client(&[([0, 256, 0, 0], &a), ([0, 10, 0, 0], &a[..10])]);
    let mut buf = [0; 600];
    assert_eq!(c.read(h(4), 0, &mut buf), Ok(266));
    assert_eq!(sent(&mut c).len(), 2);

    let mut c = client(&[([0, 0, 0, 0], b"")]);
    assert_eq!(c.read(h(4), 0, &mut buf), Ok(0));
    // Rien à lire : rien n'est demandé.
    let mut c = client(&[]);
    assert_eq!(c.read(h(4), 0, &mut []), Ok(0));
    assert!(sent(&mut c).is_empty());
}

#[test]
fn more_bytes_than_asked_are_refused() {
    let mut c = client(&[([0, 5, 0, 0], b"abcde")]);
    let mut buf = [0; 4];
    assert_eq!(c.read(h(4), 0, &mut buf), Err(Error::Malformed));
    assert_eq!(buf, [0; 4]);
}

#[test]
fn a_long_write_is_cut_into_messages() {
    let data: Vec<u8> = (0..600u32).map(|i| i as u8).collect();
    let mut c = client(&[
        ([0, 256, 0, 0], b""),
        ([0, 256, 0, 0], b""),
        ([0, 88, 0, 0], b""),
    ]);
    assert_eq!(c.write(h(4), 50, &data), Ok(()));
    assert_eq!(
        sent(&mut c),
        [
            ([4, 4, 50, 0], data[..256].to_vec()),
            ([4, 4, 306, 0], data[256..512].to_vec()),
            ([4, 4, 562, 0], data[512..].to_vec()),
        ]
    );
    // Rien à écrire : rien n'est envoyé.
    let mut c = client(&[]);
    assert_eq!(c.write(h(4), 0, b""), Ok(()));
    assert!(sent(&mut c).is_empty());
}

#[test]
fn a_partial_write_is_refused() {
    let mut c = client(&[([0, 2, 0, 0], b"")]);
    assert_eq!(c.write(h(4), 0, b"abc"), Err(Error::Malformed));
    let mut c = client(&[([0, 4, 0, 0], b"")]);
    assert_eq!(c.write(h(4), 0, b"abc"), Err(Error::Malformed));
    // Un refus au deuxième message arrête l'écriture.
    let data = [0u8; 300];
    let mut c = client(&[([0, 256, 0, 0], b""), ([9, 0, 0, 0], b"")]);
    assert_eq!(
        c.write(h(4), 0, &data),
        Err(Error::Refused(Status::NoSpace))
    );
    assert_eq!(sent(&mut c).len(), 2);
}

#[test]
fn a_listing_walks_forward_only() {
    // Réponses datées : genre et taille, création (inconnue), modification.
    let mut c = client(&[
        ([0, 1 | (5 << 8), 0, 9], b"b"),
        ([0, 2, 0, 9], b"c"),
        ([0, 0, 0, 0], b""),
    ]);
    let mut name = [0; NAME_MAX];
    let first = c.next_entry(h(2), b"", &mut name).unwrap().unwrap();
    assert_eq!(first, Entry { len: 1, meta: FILE });
    assert_eq!(&name[..1], b"b");
    let second = c.next_entry(h(2), b"b", &mut name).unwrap().unwrap();
    assert_eq!(second.meta.kind, Kind::Directory);
    assert_eq!(&name[..1], b"c");
    assert_eq!(c.next_entry(h(2), b"c", &mut name), Ok(None));
    assert_eq!(
        sent(&mut c),
        [
            ([6, 2, 1, 0], vec![]),
            ([6, 2, 1, 0], b"b".to_vec()),
            ([6, 2, 1, 0], b"c".to_vec()),
        ]
    );

    // Un service qui rend le même nom ferait tourner un parcours sans
    // fin : refusé. Un nom « d'avant » dans l'ordre des octets est
    // accepté : un dossier aux noms chiffrés suit l'ordre de leur hachage
    // (0.21.0).
    let mut c = client(&[([0, 1, 0, 0], b"b"), ([0, 1, 0, 0], b"a")]);
    assert_eq!(c.next_entry(h(2), b"b", &mut name), Err(Error::Malformed));
    let back = c.next_entry(h(2), b"b", &mut name).unwrap().unwrap();
    assert_eq!(&name[..back.len], b"a");
    // Le nom le plus long tient.
    let long = [b'n'; NAME_MAX];
    let mut c = client(&[([0, 1, 0, 0], &long)]);
    let entry = c.next_entry(h(2), b"", &mut name).unwrap().unwrap();
    assert_eq!(entry.len, NAME_MAX);
    assert_eq!(name, long);
}

#[test]
fn the_small_operations_send_exactly_their_message() {
    let done: (Words, &[u8]) = ([0; 4], b"");
    let mut c = client(&[
        done,
        done,
        done,
        done,
        done,
        ([0, 1 | (5 << 8), 0, 9], b""),
        ([0, 1 | (5 << 8), 0, 9], b""),
        ([0, 77, 0, 0], b""),
    ]);
    assert_eq!(c.close(h(3)), Ok(()));
    assert_eq!(c.truncate(h(3), 100), Ok(()));
    assert_eq!(c.make_dir(b"d/e"), Ok(()));
    assert_eq!(c.rename(b"ab", b"c/d", true), Ok(()));
    assert_eq!(c.remove(b"c/d"), Ok(()));
    assert_eq!(c.stat(h(3)), Ok(FILE));
    assert_eq!(c.stat_path(b"c"), Ok(FILE));
    assert_eq!(c.sync(), Ok(77));
    assert_eq!(
        sent(&mut c),
        [
            ([2, 3, 0, 0], vec![]),
            ([5, 3, 100, 0], vec![]),
            ([8, 0, 0, 0], b"d/e".to_vec()),
            ([9, 2, 1, 0], b"abc/d".to_vec()),
            ([10, 0, 0, 0], b"c/d".to_vec()),
            ([7, 3, 1, 0], vec![]),
            ([7, 0, 1, 0], b"c".to_vec()),
            ([11, 0, 0, 0], vec![]),
        ]
    );
}

#[test]
fn a_reply_of_another_shape_is_refused_by_each_operation() {
    // « Fait » là où un résultat est attendu se lit comme un genre ou une
    // poignée nuls ; un résultat là où « fait » est attendu, de même.
    let mut name = [0; NAME_MAX];
    let mut buf = [0; 4];
    let mut c = client(&[([0, 0, 0, 0], b"".as_slice()); 4]);
    assert_eq!(c.open(b"a", OpenFlags::READ), Err(Error::Malformed));
    assert_eq!(c.stat(h(1)), Err(Error::Malformed));
    assert_eq!(c.stat_path(b"a"), Err(Error::Malformed));
    assert_eq!(c.write(h(1), 0, b"a"), Err(Error::Malformed));
    let mut c = client(&[([0, 1, 0, 0], b"".as_slice()); 6]);
    assert_eq!(c.truncate(h(1), 0), Err(Error::Malformed));
    assert_eq!(c.make_dir(b"a"), Err(Error::Malformed));
    assert_eq!(c.rename(b"a", b"b", false), Err(Error::Malformed));
    assert_eq!(c.remove(b"a"), Err(Error::Malformed));
    assert_eq!(c.read(h(1), 0, &mut buf), Err(Error::Malformed));
    assert_eq!(c.next_entry(h(1), b"", &mut name), Err(Error::Malformed));
}

#[test]
fn a_link_is_read_in_one_message_and_never_followed() {
    let mut c = client(&[
        ([0, 11, 0, 0], b"bonjour.txt"),
        ([19, 0, 0, 0], b""),
        ([0, 5, 0, 0], b""),
    ]);
    let mut target = [0u8; DATA_MAX];
    assert_eq!(c.read_link(b"lien", &mut target), Ok(11));
    assert_eq!(&target[..11], b"bonjour.txt");
    assert_eq!(
        c.read_link(b"fichier", &mut target),
        Err(Error::Refused(Status::NotALink))
    );
    // Une longueur annoncée qui n'est pas celle reçue.
    assert_eq!(c.read_link(b"lien", &mut target), Err(Error::Malformed));
    assert_eq!(c.read_link(b"", &mut target), Err(Error::Unsendable));
    let sent = sent(&mut c);
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0], ([12, 0, 0, 0], b"lien".to_vec()));
}

#[test]
fn a_replacement_writes_beside_then_renames_over() {
    let done: (Words, &[u8]) = ([0; 4], b"");
    let opened: (Words, &[u8]) = ([0, 7, 1, 0], b"");
    let refused: (Words, &[u8]) = ([3, 0, 0, 0], b"");
    assert_eq!(REPLACE_SUFFIX, b".~sfs");
    // Ouvrir à côté (créer, exclusif, écrire), écrire, renommer
    // par-dessus, fermer en dernier.
    let open = |path: &[u8]| ([1, 19, 0, 0], path.to_vec());
    let close = ([2, 7, 0, 0], vec![]);
    let remove = |path: &[u8]| ([10, 0, 0, 0], path.to_vec());
    let mut c = client(&[opened, ([0, 2, 0, 0], b""), done, done]);
    assert_eq!(c.replace(b"a/n", b"xy"), Ok(()));
    assert_eq!(
        sent(&mut c),
        [
            open(b"a/n.~sfs"),
            ([4, 7, 0, 0], b"xy".to_vec()),
            ([9, 8, 1, 0], b"a/n.~sfsa/n".to_vec()),
            close.clone(),
        ]
    );
    // Un reste d'avant (`Exists`, 4) : supprimé, puis rouvert. Un contenu
    // vide n'envoie aucune écriture.
    let mut c = client(&[([4, 0, 0, 0], b""), done, opened, done, done]);
    assert_eq!(c.replace(b"n", b""), Ok(()));
    assert_eq!(
        sent(&mut c),
        [
            open(b"n.~sfs"),
            remove(b"n.~sfs"),
            open(b"n.~sfs"),
            ([9, 6, 1, 0], b"n.~sfsn".to_vec()),
            close.clone(),
        ]
    );
    // Écriture refusée (`NoSpace`, 9) : ne jamais renommer ; fermer,
    // retirer le fichier d'à côté ; l'erreur rendue est celle de l'écriture.
    let mut c = client(&[opened, ([9, 0, 0, 0], b""), done, done]);
    assert_eq!(c.replace(b"n", b"xy"), Err(Error::Refused(Status::NoSpace)));
    assert_eq!(
        sent(&mut c),
        [
            open(b"n.~sfs"),
            ([4, 7, 0, 0], b"xy".to_vec()),
            close.clone(),
            remove(b"n.~sfs"),
        ]
    );
    // Renommage refusé : de même, et c'est son erreur qui est rendue.
    let mut c = client(&[opened, ([4, 0, 0, 0], b""), done, refused]);
    assert_eq!(c.replace(b"n", b""), Err(Error::Refused(Status::Exists)));
    assert_eq!(
        sent(&mut c),
        [
            open(b"n.~sfs"),
            ([9, 6, 1, 0], b"n.~sfsn".to_vec()),
            close.clone(),
            remove(b"n.~sfs"),
        ]
    );
    // Remplacement fait, fermeture refusée ou transport mort ensuite : il
    // est fait, et rien n'est retiré.
    let mut c = client(&[opened, done, refused]);
    assert_eq!(c.replace(b"n", b""), Ok(()));
    assert_eq!(sent(&mut c).len(), 3);
    let mut c = client(&[opened, done]);
    c.link_mut().replies.push_back(Err(41));
    assert_eq!(c.replace(b"n", b""), Ok(()));
    assert_eq!(sent(&mut c).len(), 3);
    // Ouverture refusée, ou reste qu'on ne peut pas retirer : rien d'autre.
    let mut c = client(&[refused]);
    assert_eq!(
        c.replace(b"n", b"xy"),
        Err(Error::Refused(Status::NotFound))
    );
    assert_eq!(sent(&mut c).len(), 1);
    let mut c = client(&[([4, 0, 0, 0], b""), refused]);
    assert_eq!(
        c.replace(b"n", b"xy"),
        Err(Error::Refused(Status::NotFound))
    );
    assert_eq!(sent(&mut c).len(), 2);
    // Transport mort à l'écriture : l'erreur du transport, pas celle du
    // ménage.
    let mut c = client(&[opened]);
    c.link_mut().replies.extend([Err(42), Err(43), Err(44)]);
    assert_eq!(c.replace(b"n", b"xy"), Err(Error::Link(42)));
    assert_eq!(sent(&mut c).len(), 4);
    // Le plus long chemin permis part ; un octet de plus, ou aucun, non.
    assert_eq!(REPLACE_PATH_MAX, 125);
    let mut c = client(&[opened, done, done]);
    assert_eq!(c.replace(&[b'n'; 125], b""), Ok(()));
    assert_eq!(sent(&mut c)[1].1.len(), 255);
    let mut c = client(&[]);
    assert_eq!(c.replace(&[b'n'; 126], b"x"), Err(Error::Unsendable));
    assert_eq!(c.replace(b"", b"x"), Err(Error::Unsendable));
    assert!(sent(&mut c).is_empty());
}

#[test]
fn deriving_returns_the_handle_the_reply_carries() {
    let mut c = client(&[([0, 1, 0, 0], b"")]);
    c.link_mut().given = Some(41);
    assert_eq!(c.derive(b"Documents", false), Ok(41));
    assert_eq!(sent(&mut c), [([13, 0, 0, 0], b"Documents".to_vec())]);
    assert_eq!(c.link_mut().taking, [true]);
    let mut c = client(&[([0; 4], b"")]);
    assert_eq!(c.release(), Ok(()));
    assert_eq!(sent(&mut c), [([14, 0, 0, 0], vec![])]);
    // Les autres demandes n'acceptent aucune poignée.
    assert!(c.link_mut().taking.is_empty());
}

#[test]
fn a_derivation_without_its_handle_or_with_one_too_many_is_refused() {
    // Annoncée mais absente : défaillant.
    let mut c = client(&[([0, 1, 0, 0], b"")]);
    assert_eq!(c.derive(b"", true), Err(Error::Malformed));
    // Refusée mais portant une poignée : celle-ci est rendue pour être
    // fermée, rien n'en est gardé.
    let mut c = client(&[([14, 0, 0, 0], b"")]);
    c.link_mut().given = Some(7);
    assert_eq!(c.derive(b"a", true), Err(Error::Refused(Status::Denied)));
    assert_eq!(c.link_mut().discarded, [7]);
    // De la mauvaise forme : de même.
    let mut c = client(&[([0, 0, 0, 0], b"")]);
    c.link_mut().given = Some(8);
    assert_eq!(c.derive(b"a", false), Err(Error::Malformed));
    assert_eq!(c.link_mut().discarded, [8]);
    // Un chemin qui remonte ne part pas.
    let mut c = client(&[]);
    assert_eq!(c.derive(b"../x", false), Err(Error::Unsendable));
    assert_eq!(c.derive(b"/x", false), Err(Error::Unsendable));
    assert!(sent(&mut c).is_empty());
}

#[test]
fn the_private_directory_comes_as_a_handle() {
    let mut c = client(&[([0, 1, 0, 0], b"")]);
    c.link_mut().given = Some(43);
    assert_eq!(c.private(true), Ok(43));
    assert_eq!(sent(&mut c), [([15, 1, 0, 0], vec![])]);
    assert_eq!(c.link_mut().taking, [true]);
    // Refusé (pas de dossier privé, poignée dérivée…) : la poignée jointe
    // quand même est rendue pour être fermée.
    let mut c = client(&[([14, 0, 0, 0], b"")]);
    c.link_mut().given = Some(9);
    assert_eq!(c.private(false), Err(Error::Refused(Status::Denied)));
    assert_eq!(c.link_mut().discarded, [9]);
    assert_eq!(sent(&mut c), [([15, 0, 0, 0], vec![])]);
    // Annoncée mais absente : défaillant.
    let mut c = client(&[([0, 1, 0, 0], b"")]);
    assert_eq!(c.private(true), Err(Error::Malformed));
}

/// Un transport qui ne reçoit jamais de poignée : seulement `call`.
struct Plain;

impl Link for Plain {
    type Error = u8;

    fn call(
        &mut self,
        _: Words,
        _: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), u8> {
        reply[0] = 0xEE;
        Ok(([0, 1, 0, 0], 0))
    }
}

#[test]
fn a_link_that_takes_no_handle_cannot_derive() {
    // « Dérivé » annoncé, mais aucune poignée n'a pu venir.
    assert_eq!(
        Client::new(Plain).derive(b"a", false),
        Err(Error::Malformed)
    );
    let mut reply = [0; DATA_MAX];
    assert_eq!(
        Plain.call_taking([13, 0, 0, 0], b"a", &mut reply),
        Ok(([0, 1, 0, 0], 0, None))
    );
}
