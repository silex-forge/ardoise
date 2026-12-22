//! Les quotas par client (0.18.0) : chaque client de la table a un quota
//! d'octets et de fichiers, compté sur le volume, durable ; le dossier
//! privé d'un client `prive` a sa place gardée, qu'aucun autre ne peut
//! prendre ; aucun client ne peut fausser son compte.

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

use std::cell::RefCell;
use std::rc::Rc;

use ardoise_core::{Budget, CheckLimits, Filesystem, FsWriter, MemDevice, WriteOptions, check};
use ardoise_format::DomainKind;
use ardoise_proto::{Client, DATA_MAX, Error, Status};
use ardoise_serve::{Account, ArdoiseVolume, Quota, Server, Space, TableError, parse_table};
use common::*;

/// Le bureau partage `home` avec un quota plus grand que le volume ;
/// `reseau` et `reglages` ont 64 Kio et 8 fichiers chacun.
const TABLE: &[u8] = b"9:bureau:partage:1G/100000;14:reseau:prive:64K/8;15:reglages:prive:64K/8";
const BUREAU: u64 = 9;
const RESEAU: u64 = 14;
const REGLAGES: u64 = 15;

const SPEC: &[(&str, &[u8])] = &[
    ("home/Bienvenue.txt", b"bonjour"),
    ("home/Documents/a.txt", b"a"),
];

/// Admet la table, range les comptes, valide.
fn open(server: &Shared, table: &[u8]) -> Vec<Result<Account, Status>> {
    let mut s = server.borrow_mut();
    s.allow_derive();
    let table = parse_table(table).unwrap();
    for admission in &table {
        s.admit(admission, 5).unwrap();
    }
    let accounted: Vec<_> = s.account(&table, 6).into_iter().map(|a| a.result).collect();
    s.commit().unwrap();
    accounted
}

fn admitted(table: &[u8], blocks: u64) -> Shared {
    let server = volume(SPEC, blocks, WriteOptions::default());
    for result in open(&server, table) {
        result.unwrap();
    }
    server
}

/// Écrit dans `path` par morceaux de 16 Kio jusqu'au premier refus,
/// validant de temps en temps ; rend le refus et ce qui a été écrit.
fn fill(c: &mut Client<Loop>, path: &[u8]) -> (Status, u64) {
    let h = c.open(path, NEW).unwrap().handle;
    let chunk = vec![0xA5; 16 << 10];
    let mut at = 0u64;
    let refusal = loop {
        match c.write(h, at, &chunk) {
            Ok(()) => at += chunk.len() as u64,
            Err(Error::Refused(status)) => break status,
            Err(e) => panic!("{e:?}"),
        }
        if at.is_multiple_of(256 << 10) {
            c.sync().unwrap();
        }
    };
    c.close(h).unwrap();
    c.sync().unwrap();
    (refusal, at)
}

/// Le compte de l'objet `path` du sous-arbre de `caller` (son domaine).
fn domain_of(server: &Shared, path: &[u8]) -> (u64, u64) {
    let s = server.borrow();
    let fs = s.volume().writer();
    let budget = &mut Budget::new(1 << 20);
    let (id, _) = fs.resolve(path, budget).unwrap();
    let d = fs.stat(id, budget).unwrap().domain;
    let record = fs.domains()[d as usize];
    (record.usage, record.objects)
}

fn verified(server: &Shared) -> MemDevice {
    // La dernière génération validée, telle que le disque la porte.
    let dev = server
        .borrow()
        .volume()
        .writer()
        .committed()
        .device()
        .clone();
    let report = check(&Filesystem::mount(&dev).unwrap(), &CheckLimits::default());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    dev
}

fn remount(dev: MemDevice) -> Shared {
    let writer = FsWriter::mount(dev, WriteOptions::default()).unwrap();
    Rc::new(RefCell::new(Server::new(ArdoiseVolume::new(writer))))
}

#[test]
fn the_table_reads_quotas() {
    let table = parse_table(TABLE).unwrap();
    assert_eq!(
        table[0].quota,
        Quota {
            bytes: 1 << 30,
            objects: 100_000
        }
    );
    assert_eq!(table[0].space, Space::Shared);
    assert_eq!(
        table[1].quota,
        Quota {
            bytes: 64 << 10,
            objects: 8
        }
    );
    let one = parse_table(b"1:a:prive:4096/1:x").unwrap();
    assert_eq!(
        one[0].quota,
        Quota {
            bytes: 4096,
            objects: 1
        }
    );
    assert_eq!(one[0].adopt, [b"x".as_slice()]);
    assert_eq!(
        parse_table(b"1:a:prive:1M/1").unwrap()[0].quota.bytes,
        1 << 20
    );
    // À la borne : 1 Tio, un million de fichiers.
    let top = parse_table(b"1:a:prive:1024G/1000000").unwrap();
    assert_eq!(
        top[0].quota,
        Quota {
            bytes: 1 << 40,
            objects: 1_000_000
        }
    );
    for bad in [
        &b"1:a:prive"[..],
        b"1:a:prive:",
        b"1:a:prive:64K",
        b"1:a:prive:/8",
        b"1:a:prive:64K/",
        b"1:a:prive:0/8",
        b"1:a:prive:0K/8",
        b"1:a:prive:64K/0",
        b"1:a:prive:064K/8",
        b"1:a:prive:64K/08",
        b"1:a:prive:64k/8",
        b"1:a:prive:64T/8",
        b"1:a:prive:K/8",
        b"1:a:prive:64KK/8",
        b"1:a:prive:-1/8",
        b"1:a:prive:64K/8/2",
        b"1:a:prive:1025G/8",
        b"1:a:prive:1099511627777/8",
        b"1:a:prive:64K/1000001",
        b"1:a:prive:99999999999999999999/8",
        b"1:a:prive:17179869184G/8",
        b"1:a:prive: 64K/8",
    ] {
        assert_eq!(
            parse_table(bad)
                .err()
                .map(|e| e == TableError::Quota || e == TableError::Syntax),
            Some(true),
            "{:?}",
            String::from_utf8_lossy(bad)
        );
    }
    assert_eq!(parse_table(b"1:a:prive"), Err(TableError::Syntax));
    assert_eq!(parse_table(b"1:a:prive:64K/0"), Err(TableError::Quota));
    assert_eq!(parse_table(b"1:a:prive:64K/8:x:y"), Err(TableError::Syntax));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "remplit un volume entier, 256 octets par demande : hors de portée de Miri"
)]
fn a_client_that_fills_the_volume_leaves_the_others_able_to_write() {
    let server = admitted(TABLE, 1024);
    let mut bureau = client(&server, BUREAU);
    let mut reseau = client(&server, RESEAU);
    let mut reglages = client(&server, REGLAGES);
    let (refusal, written) = fill(&mut bureau, b"gros");
    assert_eq!(refusal, Status::NoSpace);
    assert!(written > 2 << 20, "{written}");
    // Ni un fichier de plus, ni un dossier.
    refused(bureau.make_dir(b"encore"), Status::NoSpace);
    // `reseau` et `reglages` enregistrent encore, jusqu'à leur quota, et
    // récrivent ce qu'ils ont enregistré, validation après validation.
    for round in 0..4u8 {
        for c in [&mut reseau, &mut reglages] {
            c.replace(b".etat", &vec![round; 24 << 10]).unwrap();
            c.sync().unwrap();
        }
    }
    assert_eq!(content(&mut reseau, b".etat"), vec![3; 24 << 10]);
    for name in [&b"a"[..], b"b", b"c"] {
        reseau.replace(name, b"petit").unwrap();
    }
    reseau.sync().unwrap();
    verified(&server);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "remplit un volume entier, 256 octets par demande : hors de portée de Miri"
)]
fn without_a_kept_room_the_same_filling_starves_the_others() {
    // Le défaut d'avant 0.18.0, rejoué par le cœur : rien de gardé.
    let server = volume(SPEC, 1024, WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        for admission in parse_table(TABLE).unwrap() {
            s.admit(&admission, 5).unwrap();
        }
        s.commit().unwrap();
    }
    let mut bureau = client(&server, BUREAU);
    let mut reseau = client(&server, RESEAU);
    fill(&mut bureau, b"gros");
    refused(reseau.replace(b".etat", b"x"), Status::NoSpace);
}

#[test]
fn a_client_is_refused_beyond_its_quota_without_effect() {
    let server = admitted(TABLE, 2048);
    let mut reseau = client(&server, RESEAU);
    reseau.replace(b".etat", b"avant").unwrap();
    reseau.sync().unwrap();
    // 64 Kio : un fichier de 80 Kio est refusé, l'ancien reste entier.
    refused(
        reseau.replace(b".etat", &[1; 80 << 10]),
        Status::QuotaExceeded,
    );
    assert_eq!(content(&mut reseau, b".etat"), b"avant");
    let h = reseau.open(b".etat", RW).unwrap().handle;
    // Écrire loin ne coûte que ce qui est écrit.
    reseau.truncate(h, 1 << 40).unwrap();
    reseau.write(h, (1 << 40) - 256, &[3; 256]).unwrap();
    reseau.truncate(h, 5).unwrap();
    // Le quota se remplit demande par demande (256 octets au plus) ; celle
    // qui le passerait est refusée, sans effet.
    let mut at = 5u64;
    loop {
        match reseau.write(h, at, &[2; 256]) {
            Ok(()) => at += 256,
            Err(Error::Refused(Status::QuotaExceeded)) => break,
            Err(e) => panic!("{e:?}"),
        }
    }
    assert!(at > 40 << 10 && at < 64 << 10, "{at}");
    assert_eq!(reseau.stat(h).unwrap().size, at);
    refused(reseau.write(h, 1 << 30, &[3; 256]), Status::QuotaExceeded);
    assert_eq!(reseau.stat(h).unwrap().size, at);
    reseau.truncate(h, 5).unwrap();
    reseau.close(h).unwrap();
    assert_eq!(content(&mut reseau, b".etat"), b"avant");
    // 8 fichiers ou dossiers : le dossier privé lui-même compte.
    let (_, objects) = domain_of(&server, b"prive/reseau");
    assert_eq!(objects, 2);
    for i in 0..6 {
        reseau.make_dir(format!("d{i}").as_bytes()).unwrap();
    }
    refused(reseau.make_dir(b"d6"), Status::QuotaExceeded);
    refused(reseau.open(b"f", NEW), Status::QuotaExceeded);
    // Un remplacement demande un fichier d'à côté : refusé aussi, sans
    // effet.
    refused(reseau.replace(b".etat", b"apres"), Status::QuotaExceeded);
    assert_eq!(content(&mut reseau, b".etat"), b"avant");
    reseau.remove(b"d5").unwrap();
    // Le fichier d'à côté compte le temps du remplacement : 8, puis 7.
    reseau.replace(b".etat", b"apres").unwrap();
    assert_eq!(domain_of(&server, b"prive/reseau").1, 7);
    reseau.sync().unwrap();
    verified(&server);
}

#[test]
fn the_shared_clients_count_home_and_their_private_folders_together() {
    // Sous Miri, chaque message de 256 octets coûte cher : quotas et
    // tailles divisés par 4, bornes à l'échelle, mêmes vérifications.
    let k: usize = if cfg!(miri) { 4 } else { 1 };
    let table = format!(
        "9:bureau:partage:{0}K/64;10:autre:partage:{0}K/64;14:reseau:prive:64K/8",
        256 / k
    );
    let server = admitted(table.as_bytes(), 2048);
    let mut bureau = client(&server, BUREAU);
    let mut autre = client(&server, 10);
    // `home`, `prive/bureau` et `prive/autre` : un seul compte de 512 Kio
    // (128 sous Miri).
    let own = bureau.private(true).unwrap();
    let mut mine = Client::new(Loop {
        server: Rc::clone(&server),
        caller: own,
    });
    mine.replace(b"cle", &vec![1; (200 << 10) / k]).unwrap();
    let (refusal, written) = fill(&mut autre, b"gros");
    assert_eq!(refusal, Status::QuotaExceeded);
    // Au plus ce que le compte commun laisse ; au moins (hors Miri) ce
    // qu'il laisse moins ses métadonnées. Sous Miri, les métadonnées ne
    // diminuent pas avec les quotas : au moins un morceau de `fill`.
    let high = (312 << 10) / k as u64;
    let low = if k == 1 { 192 << 10 } else { 16 << 10 };
    assert!((low..high).contains(&written), "{written}");
    refused(
        bureau.replace(b"x", &vec![2; (16 << 10) / k]),
        Status::QuotaExceeded,
    );
    // Ce qu'il range dans son dossier privé vient du même compte : le
    // déplacer ne libère rien, et ne coûte rien.
    let before = domain_of(&server, b"home");
    bureau
        .rename(b"Bienvenue.txt", b"Documents/Bienvenue.txt", false)
        .unwrap();
    assert_eq!(domain_of(&server, b"home"), before);
    assert_eq!(
        domain_of(&server, b"home"),
        domain_of(&server, b"prive/bureau")
    );
    // `reseau` n'en est pas touché.
    let mut reseau = client(&server, RESEAU);
    reseau.replace(b".etat", &vec![3; (24 << 10) / k]).unwrap();
    // Supprimer rend la place.
    autre.remove(b"gros").unwrap();
    bureau.replace(b"x", &vec![2; (16 << 10) / k]).unwrap();
    bureau.sync().unwrap();
    verified(&server);
}

#[test]
fn quotas_and_counts_survive_a_restart_and_a_power_cut() {
    let server = admitted(TABLE, 2048);
    let mut reseau = client(&server, RESEAU);
    reseau.replace(b".etat", &[1; 24 << 10]).unwrap();
    reseau.make_dir(b"d").unwrap();
    reseau.sync().unwrap();
    let counted = domain_of(&server, b"prive/reseau");
    // Écrit, pas validé : la coupure le perd, compte compris.
    reseau.replace(b"perdu", &[2; 8 << 10]).unwrap();
    assert_ne!(domain_of(&server, b"prive/reseau"), counted);
    // Ce qui attendait en mémoire n'atteint jamais le disque.
    let dev = server
        .borrow()
        .volume()
        .writer()
        .committed()
        .device()
        .clone();
    let server = remount(dev);
    for result in open(&server, TABLE) {
        result.unwrap();
    }
    assert_eq!(domain_of(&server, b"prive/reseau"), counted);
    let mut reseau = client(&server, RESEAU);
    refused(reseau.stat_path(b"perdu"), Status::NotFound);
    // Le quota tient toujours : 24 Kio tenus, 32 de plus refusés.
    refused(
        reseau.replace(b"plus", &[3; 32 << 10]),
        Status::QuotaExceeded,
    );
    reseau.replace(b"plus", &[3; 4 << 10]).unwrap();
    reseau.sync().unwrap();
    let dev = verified(&server);
    // Un second redémarrage, quota baissé dans la table : ce qui est tenu
    // reste, rien de plus n'entre.
    let server = remount(dev);
    let results = open(&server, b"9:bureau:partage:1G/100000;14:reseau:prive:16K/2");
    let over = results[1].unwrap();
    assert!(over.over, "{over:?}");
    let mut reseau = client(&server, RESEAU);
    refused(reseau.make_dir(b"e"), Status::QuotaExceeded);
    reseau.remove(b"plus").unwrap();
    reseau.sync().unwrap();
    verified(&server);
}

#[test]
fn a_client_cannot_skew_its_count() {
    let server = admitted(TABLE, 2048);
    let mut bureau = client(&server, BUREAU);
    let start = domain_of(&server, b"home");
    // Un fichier ouvert puis supprimé : sa place est rendue aussitôt, et
    // la poignée n'écrit plus rien nulle part.
    let h = bureau.open(b"ouvert", NEW).unwrap().handle;
    bureau.write(h, 0, &[1; 64 << 10]).unwrap();
    bureau.remove(b"ouvert").unwrap();
    assert_eq!(domain_of(&server, b"home"), start);
    refused(bureau.write(h, 0, &[1; 4096]), Status::NotFound);
    refused(bureau.truncate(h, 1 << 20), Status::NotFound);
    let _ = bureau.close(h);
    assert_eq!(domain_of(&server, b"home"), start);
    // Renommer, remplacer par renommage, tronquer puis regrandir : le
    // compte suit l'arbre, pas les opérations.
    bureau.replace(b"a", &[1; 40 << 10]).unwrap();
    bureau.replace(b"b", &[2; 40 << 10]).unwrap();
    let two = domain_of(&server, b"home");
    bureau.rename(b"a", b"Documents/a2", false).unwrap();
    bureau.rename(b"b", b"Documents/a2", true).unwrap();
    let one = domain_of(&server, b"home");
    assert_eq!(one.1, two.1 - 1);
    assert!(one.0 < two.0);
    let h = bureau.open(b"Documents/a2", RW).unwrap().handle;
    bureau.truncate(h, 0).unwrap();
    bureau.truncate(h, 40 << 10).unwrap();
    bureau.close(h).unwrap();
    assert!(domain_of(&server, b"home").0 < one.0);
    // Aucun lien : refusé, rien de compté.
    let mut out = [0; DATA_MAX];
    let before = domain_of(&server, b"home");
    let (words, _) = server
        .borrow_mut()
        .serve(BUREAU, [12, 0, 0, 0], b"lien", 0, &mut out);
    assert_ne!(words[0], 0);
    assert_eq!(domain_of(&server, b"home"), before);
    // Une poignée dérivée écrit dans le même compte que son origine.
    let derived = bureau.derive(b"Documents", true).unwrap();
    let mut child = Client::new(Loop {
        server: Rc::clone(&server),
        caller: derived,
    });
    child.replace(b"enfant", &[5; 8 << 10]).unwrap();
    assert_eq!(domain_of(&server, b"home").1, before.1 + 1);
    // Ce que le bureau ne nomme pas, il ne le déplace pas dans son compte.
    assert!(
        bureau
            .rename(b"Documents/enfant", b"../prive/reseau/vol", false)
            .is_err()
    );
    bureau.sync().unwrap();
    verified(&server);
}

#[test]
fn a_volume_from_before_is_taken_into_the_accounts() {
    // Tel que l'a laissé 0.17.0 : tout dans le domaine système.
    let spec: &[(&str, &[u8])] = &[
        ("home/Bienvenue.txt", b"bonjour"),
        ("home/Documents/a.txt", b"a"),
        ("home/Documents/sous/b.txt", b"b"),
        ("prive/reseau/.reseau", b"maison:phrase"),
        ("prive/bureau/cle", b"du bureau"),
        ("system/version", b"0.17.0"),
    ];
    let server = volume(spec, 2048, WriteOptions::default());
    let results = open(&server, TABLE);
    let home = results[0].unwrap();
    // home, Bienvenue.txt, Documents, a.txt, sous, b.txt, prive/bureau, cle.
    assert_eq!(home.objects, 8);
    assert!(!home.over);
    assert_eq!(results[1].unwrap().objects, 2);
    // `reglages` : dossier fait à l'admission, vide.
    assert_eq!(results[2].unwrap().objects, 1);
    let ids: Vec<u32> = results.iter().map(|r| r.unwrap().id).collect();
    assert_eq!(ids, [1, 2, 3]);
    // Un redémarrage ne refait rien, et retrouve les mêmes comptes.
    let dev = verified(&server);
    let server = remount(dev);
    let again = open(&server, TABLE);
    assert_eq!(
        again.iter().map(|r| r.unwrap().id).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(server.borrow().volume().writer().domains().len(), 4);
    verified(&server);
}

#[test]
fn a_cut_taking_over_resumes_at_the_next_start() {
    let spec: &[(&str, &[u8])] = &[
        ("home/Documents/a.txt", b"a"),
        ("home/Documents/b.txt", b"b"),
        ("home/Images/c.txt", b"c"),
    ];
    let server = volume(spec, 2048, WriteOptions::default());
    {
        let mut s = server.borrow_mut();
        for admission in parse_table(TABLE).unwrap() {
            s.admit(&admission, 5).unwrap();
        }
        s.commit().unwrap();
    }
    // Coupé après le premier pas de la reprise, validé : `home` dans un
    // compte aux limites levées, rien de ce qu'il contient.
    // Pas d'`expect` : l'erreur rendrait tout le volume à l'affichage.
    let Ok(server) = Rc::try_unwrap(server) else {
        panic!("clients rendus")
    };
    let mut w = server.into_inner().into_volume().into_writer();
    let budget = &mut Budget::new(1 << 20);
    let (home, _) = w.lookup(ardoise_format::OBJ_ROOT, b"home", budget).unwrap();
    let id = w.create_domain(u64::MAX, 0, 0, DomainKind::User).unwrap();
    w.move_to_domain(home, id, budget).unwrap();
    w.sync().unwrap();
    let server = remount(w.into_device());
    let results = open(&server, TABLE);
    let home = results[0].unwrap();
    // Le même compte, repris en entier : home, Documents, a, b, Images, c,
    // prive/bureau.
    assert_eq!(home.id, id);
    assert_eq!(home.objects, 7);
    let record = server.borrow().volume().writer().domains()[id as usize];
    assert_eq!(record.objects_limit, 100_000);
    verified(&server);
}

/// Le scénario `prive` de QEMU, sur l'hôte : volume de 8 Mio, 4 Mio de
/// modifications en attente au plus (ceux d'`ardoised`), le bureau remplit
/// `home` par demandes de 256 octets sans valider lui-même.
#[test]
#[cfg_attr(
    miri,
    ignore = "remplit un volume entier, 256 octets par demande : hors de portée de Miri"
)]
fn the_desktop_fills_a_memory_volume_as_under_qemu() {
    let options = WriteOptions {
        allow_volatile: false,
        max_pending: 4 << 20,
    };
    let server = volume(SPEC, 2048, options);
    for result in open(&server, b"1:bureau:partage:1G/100000;2:reseau:prive:256K/8") {
        result.unwrap();
    }
    let mut bureau = client(&server, 1);
    let mut reseau = client(&server, 2);
    let h = bureau.open(b"plein", NEW).unwrap().handle;
    let mut at = 0u64;
    let refusal = loop {
        match bureau.write(h, at, &[0xA5; DATA_MAX]) {
            Ok(()) => at += DATA_MAX as u64,
            Err(Error::Refused(status)) => break status,
            Err(e) => panic!("{e:?}"),
        }
    };
    bureau.close(h).unwrap();
    assert_eq!(refusal, Status::NoSpace);
    bureau.sync().unwrap();
    // 96 Kio : plus que ce que le remplissage laisse par hasard.
    for _ in 0..3 {
        reseau.replace(b"etat", &[1; 96 << 10]).unwrap();
        reseau.sync().unwrap();
    }
}
