//! Messages de la 0.20.0 : dates de création et de modification (mot 2 =
//! 1 de « lister » et de « métadonnées »), espace (opération 22), copie
//! côté service (opération 23).

// Code de test : paniquer est sa façon d'échouer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use ardoise_proto::{
    COPY_MAX, DATA_MAX, Expect, Handle, Kind, Metadata, NAME_MAX, Reply, Request, Space, Status,
};

fn h(raw: u32) -> Handle {
    Handle::new(raw).unwrap()
}

fn encode(request: &Request<'_>) -> ([u64; 4], Vec<u8>) {
    let mut data = [0; DATA_MAX];
    let (words, len) = request.encode(&mut data).expect("encodable");
    assert_eq!(Request::decode(words, &data[..len]), Ok(*request));
    (words, data[..len].to_vec())
}

fn reply(expect: Expect, reply: &Reply<'_>) -> ([u64; 4], Vec<u8>) {
    let mut data = [0; DATA_MAX];
    let (words, len) = reply.encode(&mut data).expect("encodable");
    assert_eq!(Reply::decode(expect, words, &data[..len]), Some(*reply));
    (words, data[..len].to_vec())
}

const META: Metadata = Metadata {
    kind: Kind::File,
    size: 5,
    created: Some(1_765_000_000_000_000_000),
    modified: Some(1_765_000_060_000_000_000),
};

#[test]
fn dated_listing_and_stat_set_word_two() {
    let (w, d) = encode(&Request::List {
        handle: h(2),
        after: b"a",
        dated: true,
    });
    assert_eq!((w, d.as_slice()), ([6, 2, 1, 0], &b"a"[..]));
    let (w, _) = encode(&Request::Stat {
        handle: h(9),
        dated: true,
    });
    assert_eq!(w, [7, 9, 1, 0]);
    let (w, d) = encode(&Request::StatPath {
        path: b"x/y",
        dated: true,
    });
    assert_eq!((w, d.as_slice()), ([7, 0, 1, 0], &b"x/y"[..]));
    // Sans dates : les messages d'avant, à l'octet.
    let (w, _) = encode(&Request::Stat {
        handle: h(9),
        dated: false,
    });
    assert_eq!(w, [7, 9, 0, 0]);
    for bad in [2u64, 3, u64::MAX] {
        assert_eq!(
            Request::decode([7, 9, bad, 0], &[]),
            Err(Status::BadRequest)
        );
        assert_eq!(
            Request::decode([6, 2, bad, 0], &[]),
            Err(Status::BadRequest)
        );
    }
}

#[test]
fn a_dated_request_expects_a_dated_reply() {
    let list = Request::List {
        handle: h(2),
        after: b"",
        dated: true,
    };
    assert_eq!(list.expect(), Expect::DatedEntry);
    let stat = Request::Stat {
        handle: h(1),
        dated: true,
    };
    assert_eq!(stat.expect(), Expect::DatedMeta);
    let plain = Request::Stat {
        handle: h(1),
        dated: false,
    };
    assert_eq!(plain.expect(), Expect::Meta);
}

#[test]
fn dated_replies_pack_kind_and_size_then_both_dates() {
    // Mot 1 : genre dans l'octet bas, taille au-dessus ; mot 2 : création ;
    // mot 3 : modification. Les données restent au nom, 255 octets compris.
    let packed = 1 | (5 << 8);
    let (w, d) = reply(Expect::DatedMeta, &Reply::DatedMeta(META));
    assert_eq!(
        w,
        [
            0,
            packed,
            1_765_000_000_000_000_000,
            1_765_000_060_000_000_000
        ]
    );
    assert!(d.is_empty());
    let long = [b'n'; NAME_MAX];
    let (w, d) = reply(
        Expect::DatedEntry,
        &Reply::DatedEntry {
            name: &long,
            meta: META,
        },
    );
    assert_eq!(
        w,
        [
            0,
            packed,
            1_765_000_000_000_000_000,
            1_765_000_060_000_000_000
        ]
    );
    assert_eq!(d, long);
    // La plus grande taille : 2⁵⁶ − 1 octets ; au-delà, pas de réponse.
    let big = Metadata {
        size: (1 << 56) - 1,
        ..META
    };
    reply(Expect::DatedMeta, &Reply::DatedMeta(big));
    let mut data = [0; DATA_MAX];
    let huge = Metadata {
        size: 1 << 56,
        ..META
    };
    assert_eq!(Reply::DatedMeta(huge).encode(&mut data), None);
    // La fin d'une liste datée est la même.
    let (w, d) = reply(Expect::DatedEntry, &Reply::End);
    assert_eq!((w, d.len()), ([0; 4], 0));
}

#[test]
fn an_undated_reply_keeps_its_old_shape_and_drops_the_creation() {
    // Une réponse non datée tait la création, même connue.
    let mut data = [0; DATA_MAX];
    let (w, len) = Reply::Meta(META).encode(&mut data).unwrap();
    assert_eq!((w, len), ([0, 1, 5, 1_765_000_060_000_000_000], 0));
    // Une réponse d'avant ne dit rien de la création : inconnue.
    let back = Reply::decode(Expect::Meta, w, &[]).unwrap();
    assert_eq!(
        back,
        Reply::Meta(Metadata {
            created: None,
            ..META
        })
    );
}

#[test]
fn zero_is_an_unknown_date_both_ways() {
    let unknown = Metadata {
        created: None,
        modified: None,
        ..META
    };
    let (w, _) = reply(Expect::DatedMeta, &Reply::DatedMeta(unknown));
    assert_eq!((w[2], w[3]), (0, 0));
}

#[test]
fn malformed_dated_replies_are_refused() {
    // Genre inconnu dans l'octet bas, données en trop, nom invalide.
    assert_eq!(
        Reply::decode(Expect::DatedMeta, [0, 9 | (5 << 8), 5, 9], &[]),
        None
    );
    assert_eq!(Reply::decode(Expect::DatedMeta, [0, 1, 5, 9], b"x"), None);
    assert_eq!(Reply::decode(Expect::DatedEntry, [0, 1, 5, 9], b""), None);
    assert_eq!(
        Reply::decode(Expect::DatedEntry, [0, 1, 5, 9], b"a/b"),
        None
    );
    assert_eq!(Reply::decode(Expect::DatedEntry, [0, 0, 5, 9], b"n"), None);
}

#[test]
fn space_is_operation_twenty_two() {
    let (w, d) = encode(&Request::Space);
    assert_eq!((w, d.len()), ([22, 0, 0, 0], 0));
    assert_eq!(Request::Space.expect(), Expect::Space);
    assert_eq!(Request::decode([22, 1, 0, 0], &[]), Err(Status::BadRequest));
    assert_eq!(
        Request::decode([22, 0, 0, 0], b"x"),
        Err(Status::BadRequest)
    );
    let space = Space {
        total: 64 << 20,
        free: 40 << 20,
        limit: 256 << 10,
        used: 12 << 10,
        objects_limit: 32,
        objects: 3,
    };
    let (w, d) = reply(Expect::Space, &Reply::Space(space));
    assert_eq!(w, [0, 64 << 20, 40 << 20, 0]);
    assert_eq!(d.len(), 32);
    assert_eq!(&d[..8], &(256u64 << 10).to_le_bytes());
    // Ce qu'un client peut encore écrire : le moindre du volume et du
    // quota.
    assert_eq!(space.available(), (256 << 10) - (12 << 10));
    let open = Space {
        limit: u64::MAX,
        objects_limit: u64::MAX,
        ..space
    };
    assert_eq!(open.available(), 40 << 20);
    assert_eq!(Reply::decode(Expect::Space, w, &d[..31]), None);
    // Usage au-delà de la limite (quota baissé) : rien de disponible.
    let over = Space {
        used: space.limit + 1,
        ..space
    };
    assert_eq!(over.available(), 0);
}

#[test]
fn copy_is_operation_twenty_three() {
    let copy = Request::Copy {
        from: h(3),
        from_offset: 1 << 40,
        to: h(4),
        to_offset: 7,
        len: COPY_MAX,
    };
    let (w, d) = encode(&copy);
    assert_eq!(w, [23, 3, 4, u64::from(COPY_MAX)]);
    assert_eq!(&d[..8], &(1u64 << 40).to_le_bytes());
    assert_eq!(&d[8..], &7u64.to_le_bytes());
    assert_eq!(copy.expect(), Expect::Copied);
    assert_eq!(COPY_MAX, 1 << 20);
    // Longueur nulle ou au-delà, décalage qui déborde, données mal faites.
    let offsets = [0u8; 16];
    assert_eq!(
        Request::decode([23, 3, 4, 0], &offsets),
        Err(Status::BadRequest)
    );
    assert_eq!(
        Request::decode([23, 3, 4, u64::from(COPY_MAX) + 1], &offsets),
        Err(Status::BadRequest)
    );
    assert_eq!(
        Request::decode([23, 3, 4, 1], &offsets[..15]),
        Err(Status::BadRequest)
    );
    assert_eq!(
        Request::decode([23, 0, 4, 1], &offsets),
        Err(Status::BadHandle)
    );
    assert_eq!(
        Request::decode([23, 3, 0, 1], &offsets),
        Err(Status::BadHandle)
    );
    let mut end = [0u8; 16];
    end[..8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(Request::decode([23, 3, 4, 1], &end), Err(Status::TooLarge));
    let mut end = [0u8; 16];
    end[8..].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(Request::decode([23, 3, 4, 1], &end), Err(Status::TooLarge));
    // Réponse : octets copiés, 0 (la source était finie) au plus `COPY_MAX`.
    for n in [0u32, 1, COPY_MAX] {
        let (w, _) = reply(Expect::Copied, &Reply::Copied(n));
        assert_eq!(w, [0, u64::from(n), 0, 0]);
    }
    assert_eq!(
        Reply::decode(Expect::Copied, [0, u64::from(COPY_MAX) + 1, 0, 0], &[]),
        None
    );
}

#[test]
fn an_unknown_operation_is_refused() {
    assert_eq!(Request::decode([26, 0, 0, 0], &[]), Err(Status::BadRequest));
}
