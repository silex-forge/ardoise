//! Messages du protocole : aller-retour de chacun, refus de chaque champ.

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

use ardoise_proto::{
    DATA_MAX, Expect, Handle, Hidden, KeyState, Kind, Metadata, NAME_MAX, OpenFlags, PATH_MAX,
    PHRASE_MAX, RECOVERY_LEN, RECOVERY_TEXT_LEN, Reply, Request, Status, Words, components,
    parse_recovery, recovery_text, split_last, valid_name, valid_path,
};
use gres_essai::Rng;

fn h(raw: u32) -> Handle {
    Handle::new(raw).unwrap()
}

fn round(request: Request<'_>) {
    let mut data = [0xEE; DATA_MAX];
    let (words, len) = request.encode(&mut data).expect("encodable");
    assert_eq!(Request::decode(words, &data[..len]), Ok(request));
}

fn requests() -> Vec<Request<'static>> {
    vec![
        Request::Open {
            path: b"",
            flags: OpenFlags::DIRECTORY,
        },
        Request::Open {
            path: b"a/b.txt",
            flags: OpenFlags::WRITE
                .union(OpenFlags::CREATE)
                .union(OpenFlags::EXCLUSIVE)
                .union(OpenFlags::TRUNCATE),
        },
        Request::Close { handle: h(1) },
        Request::Read {
            handle: h(0x0102),
            offset: u64::MAX - 256,
            len: 256,
        },
        Request::Read {
            handle: h(3),
            offset: 0,
            len: 1,
        },
        Request::Write {
            handle: h(u32::MAX),
            offset: 7,
            data: b"x",
        },
        Request::Truncate {
            handle: h(2),
            size: u64::MAX,
        },
        Request::List {
            handle: h(2),
            after: b"",
            dated: false,
        },
        Request::List {
            handle: h(2),
            after: "été".as_bytes(),
            dated: true,
        },
        Request::Stat {
            handle: h(9),
            dated: false,
        },
        Request::StatPath {
            path: b"",
            dated: true,
        },
        Request::StatPath {
            path: b"d/e/f",
            dated: false,
        },
        Request::MakeDir { path: b"d" },
        Request::Rename {
            from: b"a",
            to: b"b/c",
            replace: true,
        },
        Request::Rename {
            from: b"a",
            to: b"b",
            replace: false,
        },
        Request::Remove { path: b"a/b" },
        Request::Sync,
        Request::ReadLink { path: b"a/lien" },
        Request::Derive {
            path: b"",
            write: false,
        },
        Request::Derive {
            path: b"Documents/a",
            write: true,
        },
        Request::Release,
        Request::Private { write: false },
        Request::Private { write: true },
        Request::Space,
        Request::Copy {
            from: h(1),
            from_offset: 4096,
            to: h(2),
            to_offset: 0,
            len: 77,
        },
        Request::RemoveTree { path: b"a/b" },
        Request::Version { handle: h(3) },
    ]
}

#[test]
fn every_request_round_trips() {
    for request in requests() {
        round(request);
    }
    let full = [b'z'; DATA_MAX];
    round(Request::Write {
        handle: h(1),
        offset: 0,
        data: &full,
    });
}

#[test]
fn every_request_expects_its_reply() {
    let expected = [
        Expect::Opened,
        Expect::Opened,
        Expect::Done,
        Expect::Data,
        Expect::Data,
        Expect::Written,
        Expect::Done,
        Expect::Entry,
        Expect::DatedEntry,
        Expect::Meta,
        Expect::DatedMeta,
        Expect::Meta,
        Expect::Done,
        Expect::Done,
        Expect::Done,
        Expect::Done,
        Expect::Synced,
        Expect::Data,
        Expect::Derived,
        Expect::Derived,
        Expect::Done,
        Expect::Derived,
        Expect::Derived,
        Expect::Space,
        Expect::Copied,
        Expect::Done,
        Expect::Version,
    ];
    let got: Vec<Expect> = requests().iter().map(Request::expect).collect();
    assert_eq!(got, expected);
}

#[test]
fn names_follow_the_format_rule() {
    assert!(valid_name(b"a"));
    assert!(valid_name(&[b'n'; NAME_MAX]));
    assert!(valid_name("é".as_bytes()));
    assert!(!valid_name(b""));
    assert!(!valid_name(&[b'n'; NAME_MAX + 1]));
    assert!(!valid_name(b"."));
    assert!(!valid_name(b".."));
    assert!(valid_name(b"..."));
    assert!(!valid_name(b"a/b"));
    assert!(!valid_name(b"a\0"));
    assert!(!valid_name(&[0xFF]));
}

#[test]
fn paths_are_bounded_and_never_climb() {
    assert!(valid_path(b""));
    assert!(valid_path(b"a"));
    assert!(valid_path(b"a/b/c"));
    assert!(!valid_path(b"/a"));
    assert!(!valid_path(b"a/"));
    assert!(!valid_path(b"a//b"));
    assert!(!valid_path(b"a/../b"));
    assert!(!valid_path(b".."));
    assert!(!valid_path(b"a/./b"));
    assert!(!valid_path(b"/"));
    let mut long = vec![b'a'; PATH_MAX];
    long[100] = b'/';
    assert!(valid_path(&long));
    long.push(b'a');
    assert!(!valid_path(&long));
}

#[test]
fn a_path_splits_into_components() {
    assert_eq!(components(b"").count(), 0);
    let parts: Vec<&[u8]> = components(b"a/bc/d").collect();
    assert_eq!(parts, [b"a".as_slice(), b"bc", b"d"]);
    assert_eq!(split_last(b""), None);
    assert_eq!(split_last(b"a"), Some((b"".as_slice(), b"a".as_slice())));
    assert_eq!(
        split_last(b"a/bc/d"),
        Some((b"a/bc".as_slice(), b"d".as_slice()))
    );
}

#[test]
fn unsendable_requests_are_not_encoded() {
    let mut data = [0; DATA_MAX];
    let long = [b'a'; PATH_MAX + 1];
    let big = [0u8; DATA_MAX + 1];
    let bad = [
        Request::Open {
            path: b"../x",
            flags: OpenFlags::READ,
        },
        Request::Open {
            path: &long,
            flags: OpenFlags::READ,
        },
        // Drapeaux incohérents.
        Request::Open {
            path: b"a",
            flags: OpenFlags::CREATE,
        },
        Request::Read {
            handle: h(1),
            offset: 0,
            len: 0,
        },
        Request::Read {
            handle: h(1),
            offset: 0,
            len: 257,
        },
        Request::Read {
            handle: h(1),
            offset: u64::MAX - 255,
            len: 256,
        },
        Request::Write {
            handle: h(1),
            offset: 0,
            data: b"",
        },
        Request::Write {
            handle: h(1),
            offset: 0,
            data: &big,
        },
        Request::Write {
            handle: h(1),
            offset: u64::MAX,
            data: b"x",
        },
        Request::List {
            handle: h(1),
            after: b"a/b",
            dated: false,
        },
        Request::StatPath {
            path: b"a//b",
            dated: false,
        },
        Request::MakeDir { path: b"" },
        Request::Remove { path: b"" },
        Request::ReadLink { path: b"" },
        Request::Rename {
            from: b"",
            to: b"a",
            replace: false,
        },
        Request::Rename {
            from: b"a",
            to: b"",
            replace: false,
        },
        // Les deux chemins ne tiennent pas dans un message.
        Request::Rename {
            from: &long[..200],
            to: &long[..57],
            replace: false,
        },
    ];
    for request in bad {
        assert_eq!(request.encode(&mut data), None, "{request:?}");
    }
    // À la borne : 256 octets de chemins tiennent.
    assert!(
        Request::Rename {
            from: &long[..200],
            to: &long[..56],
            replace: false,
        }
        .encode(&mut data)
        .is_some()
    );
}

/// Modifie un mot d'une demande valide : refus attendu.
fn refused(request: &Request<'_>, word: usize, value: u64, status: Status) {
    let mut data = [0; DATA_MAX];
    let (mut words, len) = request.encode(&mut data).unwrap();
    words[word] = value;
    assert_eq!(
        Request::decode(words, &data[..len]),
        Err(status),
        "{request:?} mot {word} = {value:#x}"
    );
}

#[test]
fn every_field_of_a_request_is_checked() {
    for request in requests() {
        let mut data = [0; DATA_MAX];
        let (words, len) = request.encode(&mut data).unwrap();
        // Opération inconnue, ou bits hauts.
        refused(&request, 0, 0, Status::BadRequest);
        refused(&request, 0, 26, Status::BadRequest);
        refused(&request, 0, words[0] | 1 << 8, Status::BadRequest);
        refused(&request, 0, words[0] | 1 << 63, Status::BadRequest);
        // Un mot inutilisé doit être nul.
        for (word, value) in words.iter().enumerate().skip(1) {
            if *value == 0 && !uses(&request, word) {
                refused(&request, word, 1, Status::BadRequest);
            }
        }
        // Données là où il n'en faut pas.
        if len == 0 && !takes_data(&request) {
            assert_eq!(Request::decode(words, b"x"), Err(Status::BadRequest));
        }
    }
    let open = Request::Open {
        path: b"a",
        flags: OpenFlags::READ,
    };
    // Drapeaux inconnus ou incohérents.
    refused(&open, 1, 32, Status::BadRequest);
    refused(&open, 1, 1 << 8, Status::BadRequest);
    refused(&open, 1, 1, Status::BadRequest); // CREATE sans WRITE
    refused(&open, 1, 4, Status::BadRequest); // TRUNCATE sans WRITE
    refused(&open, 1, 16 | 2, Status::BadRequest); // EXCLUSIVE sans CREATE
    refused(&open, 1, 8 | 16, Status::BadRequest); // DIRECTORY et WRITE
    refused(&open, 1, 8 | 1, Status::BadRequest); // DIRECTORY et CREATE
    assert!(Request::decode([1, 16 | 1 | 2 | 4, 0, 0], b"a").is_ok());
    assert!(Request::decode([1, 8, 0, 0], b"a").is_ok());

    // Poignée nulle ou au-delà de 32 bits.
    for request in [
        Request::Close { handle: h(1) },
        Request::Read {
            handle: h(1),
            offset: 0,
            len: 1,
        },
        Request::Write {
            handle: h(1),
            offset: 0,
            data: b"x",
        },
        Request::Truncate {
            handle: h(1),
            size: 0,
        },
        Request::List {
            handle: h(1),
            after: b"",
            dated: false,
        },
    ] {
        refused(&request, 1, 0, Status::BadHandle);
        refused(&request, 1, 1 << 32, Status::BadHandle);
    }
    // `Stat` sans poignée est une demande par chemin ; au-delà de 32 bits,
    // refusée.
    refused(
        &Request::Stat {
            handle: h(1),
            dated: false,
        },
        1,
        1 << 32,
        Status::BadHandle,
    );

    // Longueur de lecture.
    let read = Request::Read {
        handle: h(1),
        offset: 0,
        len: 1,
    };
    refused(&read, 3, 0, Status::BadRequest);
    refused(&read, 3, 257, Status::BadRequest);
    refused(&read, 3, 1 << 32 | 1, Status::BadRequest);
    refused(&read, 2, u64::MAX, Status::TooLarge);
    // Écriture au-delà de 2⁶⁴, ou vide.
    let write = Request::Write {
        handle: h(1),
        offset: 0,
        data: b"ab",
    };
    refused(&write, 2, u64::MAX - 1, Status::TooLarge);
    assert_eq!(Request::decode([4, 1, 0, 0], b""), Err(Status::BadRequest));

    // Chemins et noms.
    assert_eq!(
        Request::decode([1, 0, 0, 0], b"a/../b"),
        Err(Status::InvalidName)
    );
    assert_eq!(
        Request::decode([6, 1, 0, 0], b"a/b"),
        Err(Status::InvalidName)
    );
    assert_eq!(
        Request::decode([7, 0, 0, 0], b"/"),
        Err(Status::InvalidName)
    );
    assert_eq!(Request::decode([7, 1, 0, 0], b"a"), Err(Status::BadRequest));
    assert_eq!(Request::decode([8, 0, 0, 0], b""), Err(Status::InvalidName));
    assert_eq!(
        Request::decode([10, 0, 0, 0], b""),
        Err(Status::InvalidName)
    );
    // Renommage : coupure hors des données, moitié vide, drapeau inconnu.
    assert_eq!(
        Request::decode([9, 3, 0, 0], b"ab"),
        Err(Status::BadRequest)
    );
    assert_eq!(
        Request::decode([9, 0, 0, 0], b"ab"),
        Err(Status::InvalidName)
    );
    assert_eq!(
        Request::decode([9, 2, 0, 0], b"ab"),
        Err(Status::InvalidName)
    );
    assert_eq!(
        Request::decode([9, 1, 2, 0], b"ab"),
        Err(Status::BadRequest)
    );
    assert_eq!(
        Request::decode([9, 1, 1, 0], b"ab"),
        Ok(Request::Rename {
            from: b"a",
            to: b"b",
            replace: true
        })
    );
    // Données plus longues qu'un message.
    let big = [b'a'; DATA_MAX + 1];
    assert_eq!(Request::decode([4, 1, 0, 0], &big), Err(Status::BadRequest));
}

fn uses(request: &Request<'_>, word: usize) -> bool {
    match request {
        Request::Open { .. } | Request::Derive { .. } | Request::Private { .. } => word == 1,
        // Le mot 1 d'une demande de métadonnées choisit poignée ou chemin ;
        // le mot 2 d'une liste ou de métadonnées, les dates (0.20.0).
        Request::Close { .. } => word == 1,
        Request::List { .. } | Request::Stat { .. } | Request::StatPath { .. } => word <= 2,
        Request::Copy { .. } => true,
        Request::Read { .. } => true,
        Request::Version { .. } => word == 1,
        Request::Write { .. } | Request::Truncate { .. } | Request::Rename { .. } => word <= 2,
        Request::Unlock { .. } | Request::ChangePassphrase { .. } | Request::Rotate { .. } => {
            word == 1
        }
        Request::MakeDir { .. }
        | Request::Remove { .. }
        | Request::RemoveTree { .. }
        | Request::Sync
        | Request::ReadLink { .. }
        | Request::Release
        | Request::KeyState
        | Request::Activate { .. }
        | Request::Lock
        | Request::Space => false,
    }
}

fn takes_data(request: &Request<'_>) -> bool {
    matches!(
        request,
        Request::Open { .. }
            | Request::List { .. }
            | Request::StatPath { .. }
            | Request::Derive { .. }
            | Request::Copy { .. }
    )
}

fn meta(kind: Kind) -> Metadata {
    Metadata {
        kind,
        size: 42,
        created: None,
        modified: Some(7),
    }
}

fn replies() -> Vec<(Expect, Reply<'static>)> {
    vec![
        (Expect::Done, Reply::Done),
        (
            Expect::Opened,
            Reply::Opened {
                handle: h(0x0301),
                kind: Kind::File,
                size: u64::MAX,
            },
        ),
        (Expect::Data, Reply::Data(b"")),
        (Expect::Data, Reply::Data(b"abc")),
        (Expect::Written, Reply::Written(256)),
        (
            Expect::Entry,
            Reply::Entry {
                name: b"n",
                meta: meta(Kind::Directory),
            },
        ),
        (Expect::Entry, Reply::End),
        (Expect::Meta, Reply::Meta(meta(Kind::File))),
        (Expect::Synced, Reply::Synced { generation: 9 }),
        (Expect::Version, Reply::Version(u64::MAX)),
        (Expect::Derived, Reply::Derived),
        (
            Expect::DatedEntry,
            Reply::DatedEntry {
                name: b"d",
                meta: Metadata {
                    created: Some(3),
                    ..meta(Kind::File)
                },
            },
        ),
        (Expect::DatedEntry, Reply::End),
        (Expect::DatedMeta, Reply::DatedMeta(meta(Kind::Directory))),
        (
            Expect::Space,
            Reply::Space(ardoise_proto::Space {
                total: 1 << 30,
                free: 1 << 20,
                limit: u64::MAX,
                used: 4096,
                objects_limit: u64::MAX,
                objects: 1,
            }),
        ),
        (Expect::Copied, Reply::Copied(0)),
        (Expect::Copied, Reply::Copied(ardoise_proto::COPY_MAX)),
        (Expect::Rekeyed, Reply::Rekeyed(ardoise_proto::Old::Erased)),
        (Expect::Rekeyed, Reply::Rekeyed(ardoise_proto::Old::Left)),
        (
            Expect::NewKey,
            Reply::NewKey {
                key: ardoise_proto::Hidden(&[7; 32]),
                old: ardoise_proto::Old::Left,
            },
        ),
    ]
}

#[test]
fn every_reply_round_trips() {
    for (expect, reply) in replies() {
        let mut data = [0xEE; DATA_MAX];
        let (words, len) = reply.encode(&mut data).expect("encodable");
        assert_eq!(Reply::decode(expect, words, &data[..len]), Some(reply));
    }
    for expect in [
        Expect::Done,
        Expect::Opened,
        Expect::Data,
        Expect::Written,
        Expect::Entry,
        Expect::Meta,
        Expect::Synced,
        Expect::Derived,
    ] {
        for code in 1..=25 {
            let status = Status::from_code(code).unwrap();
            assert_eq!(status.code(), code);
            let mut data = [0; DATA_MAX];
            let reply = Reply::Refused(status);
            let (words, len) = reply.encode(&mut data).unwrap();
            assert_eq!((words, len), ([code, 0, 0, 0], 0));
            assert_eq!(Reply::decode(expect, words, &[]), Some(reply));
        }
    }
    assert_eq!(Status::from_code(0), None);
    assert_eq!(Status::from_code(26), None);
}

/// Une opération de clés faite (0.22.0) : l'ancien secret effacé, la
/// réponse est sur le fil celle d'avant (`Done`, `Data`) ; non effacé, le
/// mot 2 le dit, et rien d'autre n'y est admis. La clé ne se montre pas.
#[test]
fn a_key_reply_says_what_is_left_of_the_old_secret() {
    use ardoise_proto::{Hidden, Old};
    let key = [0x5A_u8; 32];
    let (mut a, mut b) = ([0xEE; DATA_MAX], [0xEE; DATA_MAX]);
    assert_eq!(
        Reply::Rekeyed(Old::Erased).encode(&mut a),
        Reply::Done.encode(&mut b)
    );
    let erased = Reply::NewKey {
        key: Hidden(&key),
        old: Old::Erased,
    };
    assert_eq!(erased.encode(&mut a), Reply::Data(&key).encode(&mut b));
    assert_eq!(a, b);
    assert_eq!(
        Reply::Rekeyed(Old::Left).encode(&mut a),
        Some(([0, 0, 1, 0], 0))
    );
    let left = Reply::NewKey {
        key: Hidden(&key),
        old: Old::Left,
    };
    assert_eq!(left.encode(&mut a), Some(([0, 32, 1, 0], 32)));
    assert_eq!(
        Reply::decode(Expect::NewKey, [0, 32, 1, 0], &a[..32]),
        Some(left)
    );
    assert_eq!(
        Reply::decode(Expect::Rekeyed, [0, 0, 1, 0], &[]),
        Some(Reply::Rekeyed(Old::Left))
    );
    assert_eq!(format!("{left:?}"), "NewKey { key: Hidden(…), old: Left }");
    for (expect, words, len) in [
        (Expect::Rekeyed, [0, 0, 2, 0], 0),
        (Expect::Rekeyed, [0, 1, 0, 0], 0),
        (Expect::Rekeyed, [0, 0, 0, 1], 0),
        (Expect::Rekeyed, [0, 0, 0, 0], 1),
        (Expect::NewKey, [0, 32, 3, 0], 32),
        (Expect::NewKey, [0, 32, 0, 1], 32),
        (Expect::NewKey, [0, 31, 0, 0], 32),
        // Un client d'avant la 0.22.0 ne lit pas « non effacé » pour une
        // réussite sans réserve : il refuse la réponse.
        (Expect::Done, [0, 0, 1, 0], 0),
        (Expect::Data, [0, 32, 1, 0], 32),
    ] {
        assert_eq!(
            Reply::decode(expect, words, &a[..len]),
            None,
            "{expect:?} {words:?}"
        );
    }
    // Rotation incertaine : la clé de secours quand même, mot 2 à 2 ; un
    // changement de phrase n'a pas cette réponse.
    let unsettled = Reply::NewKey {
        key: Hidden(&key),
        old: Old::Unsettled,
    };
    let (words, len) = unsettled.encode(&mut a).unwrap();
    assert_eq!((words, len), ([0, 32, 2, 0], 32));
    assert_eq!(
        Reply::decode(Expect::NewKey, words, &a[..len]),
        Some(unsettled)
    );
    assert_eq!(Reply::decode(Expect::Rekeyed, [0, 0, 2, 0], &[]), None);
    for (old, code) in [(Old::Erased, 0), (Old::Left, 1), (Old::Unsettled, 2)] {
        assert_eq!(old.code(), code);
        assert_eq!(Old::from_code(code), Some(old));
    }
    assert_eq!(Old::from_code(3), None);
}

/// La réponse secrète (0.21.1) s'encode comme `Data` : le client la lit
/// en `Data`, et son `Debug` ne montre rien ; seules les demandes 16 à 21
/// sont des demandes de clés.
#[test]
fn a_secret_reply_is_encoded_like_data_and_never_shown() {
    let key = [0x5A_u8; 32];
    let (mut a, mut b) = ([0xEE; DATA_MAX], [0xEE; DATA_MAX]);
    let secret = Reply::Secret(ardoise_proto::Hidden(&key));
    assert_eq!(secret.encode(&mut a), Reply::Data(&key).encode(&mut b));
    assert_eq!(a, b);
    assert_eq!(
        Reply::decode(Expect::Data, [0, 32, 0, 0], &a[..32]),
        Some(Reply::Data(&key))
    );
    assert_eq!(format!("{secret:?}"), "Secret(Hidden(…))");
    let keys: Vec<u64> = (0..64)
        .filter(|&op| ardoise_proto::is_key_request([op, 0, 0, 0]))
        .collect();
    assert_eq!(keys, (16..=21).collect::<Vec<_>>());
}

#[test]
fn unrepresentable_replies_are_not_encoded() {
    let mut data = [0; DATA_MAX];
    let big = [b'a'; DATA_MAX + 1];
    assert_eq!(Reply::Data(&big).encode(&mut data), None);
    assert!(Reply::Data(&big[..DATA_MAX]).encode(&mut data).is_some());
    assert_eq!(Reply::Written(257).encode(&mut data), None);
    assert_eq!(Reply::Written(0).encode(&mut data), None);
    for name in [b"".as_slice(), b"a/b", &big[..NAME_MAX + 1]] {
        let entry = Reply::Entry {
            name,
            meta: meta(Kind::File),
        };
        assert_eq!(entry.encode(&mut data), None);
    }
}

/// Modifie un mot d'une réponse valide : illisible.
fn malformed(expect: Expect, reply: &Reply<'_>, word: usize, value: u64) {
    let mut data = [0; DATA_MAX];
    let (mut words, len) = reply.encode(&mut data).unwrap();
    words[word] = value;
    assert_eq!(
        Reply::decode(expect, words, &data[..len]),
        None,
        "{reply:?} mot {word} = {value:#x}"
    );
}

#[test]
fn every_field_of_a_reply_is_checked() {
    for (expect, reply) in replies() {
        let mut data = [0; DATA_MAX];
        let (words, len): (Words, usize) = reply.encode(&mut data).unwrap();
        // État inconnu.
        malformed(expect, &reply, 0, 26);
        malformed(expect, &reply, 0, u64::MAX);
        // Un refus ne porte rien d'autre.
        let mut refusal = words;
        refusal[0] = 3;
        if words[1..] != [0, 0, 0] || len != 0 {
            assert_eq!(Reply::decode(expect, refusal, &data[..len]), None);
        }
    }
    let opened = Reply::Opened {
        handle: h(1),
        kind: Kind::File,
        size: 0,
    };
    malformed(Expect::Opened, &opened, 1, 0);
    malformed(Expect::Opened, &opened, 1, 1 << 32);
    malformed(Expect::Opened, &opened, 2, 0);
    malformed(Expect::Opened, &opened, 2, 5);
    assert_eq!(Reply::decode(Expect::Opened, [0, 1, 1, 0], b"x"), None);

    // Données : la longueur annoncée est celle reçue.
    assert_eq!(Reply::decode(Expect::Data, [0, 2, 0, 0], b"abc"), None);
    assert_eq!(Reply::decode(Expect::Data, [0, 3, 1, 0], b"abc"), None);
    assert_eq!(Reply::decode(Expect::Data, [0, 3, 0, 1], b"abc"), None);
    let big = [0u8; DATA_MAX + 1];
    assert_eq!(Reply::decode(Expect::Data, [0, 257, 0, 0], &big), None);

    let written = Reply::Written(5);
    malformed(Expect::Written, &written, 1, 0);
    malformed(Expect::Written, &written, 1, 257);
    malformed(Expect::Written, &written, 2, 1);
    malformed(Expect::Written, &written, 3, 1);
    assert_eq!(Reply::decode(Expect::Written, [0, 5, 0, 0], b"x"), None);

    // Entrée : genre connu, nom valide ; la fin ne porte rien.
    assert_eq!(Reply::decode(Expect::Entry, [0, 5, 0, 0], b"n"), None);
    assert_eq!(Reply::decode(Expect::Entry, [0, 1, 0, 0], b"a/b"), None);
    assert_eq!(Reply::decode(Expect::Entry, [0, 1, 0, 0], b""), None);
    assert_eq!(Reply::decode(Expect::Entry, [0, 0, 1, 0], b""), None);
    assert_eq!(Reply::decode(Expect::Entry, [0, 0, 0, 1], b""), None);
    assert_eq!(Reply::decode(Expect::Entry, [0, 0, 0, 0], b"n"), None);

    let metadata = Reply::Meta(meta(Kind::File));
    malformed(Expect::Meta, &metadata, 1, 0);
    malformed(Expect::Meta, &metadata, 1, 5);
    assert_eq!(Reply::decode(Expect::Meta, [0, 1, 0, 0], b"x"), None);

    assert_eq!(Reply::decode(Expect::Synced, [0, 1, 1, 0], b""), None);
    assert_eq!(Reply::decode(Expect::Synced, [0, 1, 0, 1], b""), None);
    assert_eq!(Reply::decode(Expect::Synced, [0, 1, 0, 0], b"x"), None);

    assert_eq!(Reply::decode(Expect::Done, [0, 1, 0, 0], b""), None);
    assert_eq!(Reply::decode(Expect::Done, [0, 0, 1, 0], b""), None);
    assert_eq!(Reply::decode(Expect::Done, [0, 0, 0, 1], b""), None);
    assert_eq!(Reply::decode(Expect::Done, [0, 0, 0, 0], b"x"), None);

    // Dérivé : une poignée annoncée, rien d'autre.
    malformed(Expect::Derived, &Reply::Derived, 1, 0);
    malformed(Expect::Derived, &Reply::Derived, 1, 2);
    malformed(Expect::Derived, &Reply::Derived, 2, 1);
    malformed(Expect::Derived, &Reply::Derived, 3, 1);
    assert_eq!(Reply::decode(Expect::Derived, [0, 1, 0, 0], b"x"), None);
}

#[test]
fn any_message_decodes_without_panic_and_re_encodes_to_itself() {
    let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0;
    // Sous Miri, cent fois moins de cas : l'interprète y passerait des heures.
    let cases = if cfg!(miri) { 2_000 } else { 200_000 };
    for _ in 0..cases {
        let small = |r: &mut Rng| match r.next_u64() % 4 {
            0 => r.next_u64(),
            1 => r.next_u64() % 20,
            2 => r.next_u64() % 300,
            _ => 0,
        };
        let words = [
            rng.next_u64() % 16,
            small(&mut rng),
            small(&mut rng),
            small(&mut rng),
        ];
        let len = (rng.next_u64() % 8) as usize;
        let mut data = [0u8; 8];
        for byte in &mut data {
            *byte = b"ab/.\0"[(rng.next_u64() % 5) as usize];
        }
        if let Ok(request) = Request::decode(words, &data[..len]) {
            accepted += 1;
            let mut out = [0; DATA_MAX];
            let (again, n) = request.encode(&mut out).expect("décodé donc encodable");
            assert_eq!((again, &out[..n]), (words, &data[..len]));
        }
        for expect in [
            Expect::Done,
            Expect::Opened,
            Expect::Data,
            Expect::Written,
            Expect::Entry,
            Expect::Meta,
            Expect::Synced,
            Expect::Derived,
        ] {
            let mut words = words;
            words[0] %= 3;
            if let Some(reply) = Reply::decode(expect, words, &data[..len]) {
                let mut out = [0; DATA_MAX];
                let (again, n) = reply.encode(&mut out).expect("décodée donc encodable");
                assert_eq!((again, &out[..n]), (words, &data[..len]));
            }
        }
    }
    assert!(
        accepted > cases / 200,
        "{accepted} demandes acceptées seulement"
    );
}

#[test]
fn flags_combine_as_a_set() {
    let both = OpenFlags::WRITE.union(OpenFlags::CREATE);
    // Réunir deux fois le même drapeau ne l'ôte pas.
    assert_eq!(both.union(OpenFlags::WRITE), both);
    assert_eq!(both.bits(), 17);
    assert!(both.contains(OpenFlags::WRITE) && both.contains(OpenFlags::CREATE));
    assert!(!both.contains(OpenFlags::TRUNCATE));
    assert!(!OpenFlags::WRITE.contains(both));
    assert!(both.coherent() && !OpenFlags::CREATE.coherent());
}

#[test]
fn the_four_kinds_have_their_codes() {
    let kinds = [Kind::File, Kind::Directory, Kind::Link, Kind::Other];
    for (kind, code) in kinds.into_iter().zip(1u64..) {
        assert_eq!(kind.code(), code);
        assert_eq!(Kind::from_code(code), Some(kind));
        let reply = Reply::Meta(meta(kind));
        let mut data = [0; DATA_MAX];
        let (words, len) = reply.encode(&mut data).unwrap();
        assert_eq!(
            Reply::decode(Expect::Meta, words, &data[..len]),
            Some(reply)
        );
    }
    assert_eq!(Kind::from_code(0), None);
    assert_eq!(Kind::from_code(5), None);
}

#[test]
fn reading_a_link_is_operation_twelve_and_expects_data() {
    let request = Request::ReadLink { path: b"lien" };
    let mut data = [0; DATA_MAX];
    let (words, len) = request.encode(&mut data).unwrap();
    assert_eq!((words, &data[..len]), ([12, 0, 0, 0], b"lien".as_slice()));
    assert_eq!(request.expect(), Expect::Data);
    assert_eq!(Status::NotALink.code(), 19);
    assert_eq!(Status::Unsupported.code(), 20);
}

#[test]
fn deriving_is_operation_thirteen_and_releasing_fourteen() {
    let mut data = [0; DATA_MAX];
    let derive = Request::Derive {
        path: b"Documents",
        write: true,
    };
    let (words, len) = derive.encode(&mut data).unwrap();
    assert_eq!(
        (words, &data[..len]),
        ([13, 1, 0, 0], b"Documents".as_slice())
    );
    let (words, len) = Request::Release.encode(&mut data).unwrap();
    assert_eq!((words, len), ([14, 0, 0, 0], 0));
    // Le droit d'écrire est un booléen, rien d'autre.
    assert_eq!(Request::decode([13, 2, 0, 0], b""), Err(Status::BadRequest));
    // Aucun chemin qui remonte, absolu, ou d'un composant vide.
    for path in [
        b"..".as_slice(),
        b"a/..",
        b"/a",
        b"/",
        b"a//b",
        b"a/",
        b".",
        b"a/./b",
        b"a\0",
    ] {
        assert_eq!(
            Request::decode([13, 0, 0, 0], path),
            Err(Status::InvalidName),
            "{path:?}"
        );
        let request = Request::Derive { path, write: false };
        assert!(request.encode(&mut data).is_none());
    }
    // La réponse annonce une poignée ; un refus n'en annonce aucune.
    assert_eq!(Reply::Derived.encode(&mut data), Some(([0, 1, 0, 0], 0)));
    assert_eq!(
        Reply::decode(Expect::Derived, [14, 0, 0, 0], b""),
        Some(Reply::Refused(Status::Denied))
    );
}

#[test]
fn the_private_directory_is_operation_fifteen() {
    let mut data = [0; DATA_MAX];
    for (write, word) in [(false, 0), (true, 1)] {
        let request = Request::Private { write };
        assert_eq!(request.encode(&mut data), Some(([15, word, 0, 0], 0)));
        assert_eq!(request.expect(), Expect::Derived);
        assert_eq!(Request::decode([15, word, 0, 0], b""), Ok(request));
    }
    // Le droit d'écrire est un booléen ; aucun autre mot, aucune donnée :
    // le dossier privé ne se nomme pas, il se déduit de l'appelant.
    assert_eq!(Request::decode([15, 2, 0, 0], b""), Err(Status::BadRequest));
    assert_eq!(Request::decode([15, 0, 1, 0], b""), Err(Status::BadRequest));
    assert_eq!(Request::decode([15, 0, 0, 1], b""), Err(Status::BadRequest));
    assert_eq!(
        Request::decode([15, 1, 0, 0], b"autre"),
        Err(Status::BadRequest)
    );
    assert_eq!(
        Request::decode([15, 0, 0, 0], b".."),
        Err(Status::BadRequest)
    );
    // Au-delà des demandes connues (1 à 25, 0.21.0) : toujours inconnu.
    assert_eq!(Request::decode([26, 0, 0, 0], b""), Err(Status::BadRequest));
}

#[test]
fn key_requests_are_operations_sixteen_to_twenty_one() {
    let key = [0x42u8; RECOVERY_LEN];
    let cases = [
        (Request::KeyState, [16, 0, 0, 0], &b""[..], Expect::Data),
        (
            Request::Activate {
                phrase: Hidden(b"phrase d'essai"),
            },
            [17, 0, 0, 0],
            &b"phrase d'essai"[..],
            Expect::Data,
        ),
        (
            Request::Unlock {
                recovery: false,
                secret: Hidden(b"p"),
            },
            [18, 0, 0, 0],
            &b"p"[..],
            Expect::Done,
        ),
        (
            Request::Unlock {
                recovery: true,
                secret: Hidden(&key),
            },
            [18, 1, 0, 0],
            &key[..],
            Expect::Done,
        ),
        (
            Request::ChangePassphrase {
                current: Hidden(b"ab"),
                new: Hidden(b"cde"),
            },
            [19, 2, 0, 0],
            &b"abcde"[..],
            Expect::Rekeyed,
        ),
        (
            Request::Rotate {
                current: Hidden(b"ab"),
                new: Hidden(b"cde"),
            },
            [20, 2, 0, 0],
            &b"abcde"[..],
            Expect::NewKey,
        ),
        (Request::Lock, [21, 0, 0, 0], &b""[..], Expect::Done),
    ];
    for (request, words, data, expect) in cases {
        let mut out = [0; DATA_MAX];
        let (w, len) = request.encode(&mut out).unwrap();
        assert_eq!((w, &out[..len]), (words, data));
        assert_eq!(Request::decode(words, data), Ok(request));
        assert_eq!(request.expect(), expect);
        // Mots inutilisés : refusés.
        for i in 2..4 {
            let mut bad = words;
            bad[i] = 1;
            assert_eq!(Request::decode(bad, data), Err(Status::BadRequest));
        }
    }
    let bad = |words: Words, data: &[u8]| {
        assert_eq!(Request::decode(words, data), Err(Status::BadRequest));
    };
    // Phrases : jamais vides, au plus PHRASE_MAX octets.
    bad([17, 0, 0, 0], b"");
    bad([17, 0, 0, 0], &[b'a'; PHRASE_MAX + 1]);
    assert!(Request::decode([17, 0, 0, 0], &[b'a'; PHRASE_MAX]).is_ok());
    bad([18, 0, 0, 0], b"");
    bad([18, 2, 0, 0], b"p");
    // Clé de secours : exactement 32 octets.
    bad([18, 1, 0, 0], &key[..31]);
    bad([18, 1, 0, 0], &[0; 33]);
    // Coupe hors des données, ou qui laisse une phrase vide.
    bad([19, 6, 0, 0], b"abcde");
    bad([19, 0, 0, 0], b"abcde");
    bad([20, 5, 0, 0], b"abcde");
    bad([16, 0, 0, 0], b"x");
    bad([21, 1, 0, 0], b"");
    // Ce qui ne s'enverrait pas ne s'encode pas.
    let mut out = [0; DATA_MAX];
    assert!(
        Request::Activate {
            phrase: Hidden(b"")
        }
        .encode(&mut out)
        .is_none()
    );
}

#[test]
fn secrets_never_show_in_debug_output() {
    let phrase = b"phrase-temoin-du-debogage";
    let key = [0xA7u8; RECOVERY_LEN];
    for request in [
        Request::Activate {
            phrase: Hidden(phrase),
        },
        Request::Unlock {
            recovery: false,
            secret: Hidden(phrase),
        },
        Request::Unlock {
            recovery: true,
            secret: Hidden(&key),
        },
        Request::ChangePassphrase {
            current: Hidden(phrase),
            new: Hidden(phrase),
        },
        Request::Rotate {
            current: Hidden(phrase),
            new: Hidden(phrase),
        },
    ] {
        let shown = format!("{request:?}");
        assert!(!shown.contains("temoin"), "{shown}");
        assert!(!shown.contains("167"), "{shown}");
        assert!(shown.contains("Hidden(…)"));
    }
}

#[test]
fn key_statuses_and_states_have_their_codes() {
    for (status, code) in [
        (Status::Locked, 21),
        (Status::BadSecret, 22),
        (Status::NoEntropy, 23),
        (Status::Integrity, 24),
        (Status::Unsettled, 25),
    ] {
        assert_eq!(status.code(), code);
        assert_eq!(Status::from_code(code), Some(status));
    }
    assert_eq!(Status::from_code(26), None);
    for (state, code) in [
        (KeyState::Clear, 0),
        (KeyState::Locked, 1),
        (KeyState::Unlocked, 2),
    ] {
        assert_eq!(state.code(), code);
        assert_eq!(KeyState::from_code(code), Some(state));
    }
    assert_eq!(KeyState::from_code(3), None);
}

#[test]
fn the_recovery_key_reads_back_from_its_text() {
    let key: [u8; RECOVERY_LEN] = core::array::from_fn(|i| (i as u8).wrapping_mul(37));
    let text = recovery_text(&key);
    assert_eq!(text.len(), RECOVERY_TEXT_LEN);
    assert_eq!(RECOVERY_TEXT_LEN, 79);
    assert_eq!(&text[..10], b"0025-4A6F-");
    assert_eq!(parse_recovery(&text), Some(key));
    let lower = text.to_ascii_lowercase();
    assert_eq!(parse_recovery(&lower), Some(key));
    let bare: Vec<u8> = text.iter().copied().filter(|&c| c != b'-').collect();
    assert_eq!(parse_recovery(&bare), Some(key));
    let spaced: Vec<u8> = text
        .iter()
        .map(|&c| if c == b'-' { b' ' } else { c })
        .collect();
    assert_eq!(parse_recovery(&spaced), Some(key));
    // Un chiffre de trop ou de moins, un caractère étranger : refusé.
    assert_eq!(parse_recovery(&text[1..]), None);
    let mut longer = text.to_vec();
    longer.push(b'0');
    assert_eq!(parse_recovery(&longer), None);
    let mut wrong = text;
    wrong[0] = b'G';
    assert_eq!(parse_recovery(&wrong), None);
    assert_eq!(parse_recovery(b""), None);
}
