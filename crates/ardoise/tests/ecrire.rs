//! Les commandes qui écrivent (`mkdir`, `put`, `rm`) et `scrub`, de bout en
//! bout sur une image de l'hôte.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ardoise"))
        .args(args)
        .output()
        .unwrap()
}

/// Dossier de travail du test, sous `target/`, et une image construite
/// depuis un dossier d'un seul fichier.
fn image(name: &str) -> (PathBuf, String) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/essais-cli")
        .join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/mot"), b"bonjour").unwrap();
    let img = dir.join("img").to_str().unwrap().to_string();
    let out = run(&[
        "mkfs",
        dir.join("src").to_str().unwrap(),
        &img,
        "--blocks",
        "256",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    (dir, img)
}

fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn errors(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn directories_and_files_are_written_replaced_and_removed() {
    let (dir, img) = image("ecrire");
    assert_eq!(run(&["mkdir", &img, "a"]).status.code(), Some(0));
    let out = run(&["mkdir", &img, "a/b/"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(text(&out).contains("génération 3"), "{out:?}");
    let out = run(&["mkdir", &img, "a/b"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(errors(&out).contains("existe déjà"), "{out:?}");
    let out = run(&["mkdir", &img, "absent/c"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(errors(&out).contains("introuvable"), "{out:?}");

    // Un fichier de 200 Kio, puis son remplacement par un plus court.
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();
    let host = dir.join("gros");
    std::fs::write(&host, &big).unwrap();
    let out = run(&["put", &img, host.to_str().unwrap(), "a/b/gros"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(text(&out).contains("200000 octets"), "{out:?}");
    assert_eq!(run(&["cat", &img, "a/b/gros"]).stdout, big);
    std::fs::write(&host, b"court").unwrap();
    assert_eq!(
        run(&["put", &img, host.to_str().unwrap(), "a/b/gros"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(run(&["cat", &img, "a/b/gros"]).stdout, b"court");
    // On n'écrit pas un fichier à la place d'un dossier.
    let out = run(&["put", &img, host.to_str().unwrap(), "a/b"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(errors(&out).contains("pas un fichier"), "{out:?}");
    let out = run(&["put", &img, dir.join("nulle-part").to_str().unwrap(), "x"]);
    assert_eq!(out.status.code(), Some(2));

    let out = run(&["rm", &img, "a/b"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(errors(&out).contains("pas vide"), "{out:?}");
    assert_eq!(run(&["rm", &img, "a/b/gros"]).status.code(), Some(0));
    assert_eq!(run(&["rm", &img, "a/b"]).status.code(), Some(0));
    assert_eq!(run(&["rm", &img, "a/b"]).status.code(), Some(2));
    let out = run(&["ls", &img, "a"]);
    assert_eq!((out.status.code(), text(&out).as_str()), (Some(0), ""));
    // Le fichier d'origine n'a pas bougé ; le volume est sain.
    assert_eq!(run(&["cat", &img, "mot"]).stdout, b"bonjour");
    let out = run(&["check", &img]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    for args in [
        &["mkdir", &img][..],
        &["rm", &img],
        &["put", &img, "x"],
        &["scrub"],
    ] {
        assert_eq!(run(args).status.code(), Some(2));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn scrub_says_healthy_then_names_a_damaged_block() {
    let (dir, img) = image("scrub");
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8 | 1).collect();
    let host = dir.join("f");
    std::fs::write(&host, &data).unwrap();
    assert_eq!(
        run(&["put", &img, host.to_str().unwrap(), "f"])
            .status
            .code(),
        Some(0)
    );
    let out = run(&["scrub", &img]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(text(&out).ends_with("sain\n"), "{out:?}");
    // Un bit du contenu, retrouvé dans l'image, est retourné.
    let mut bytes = std::fs::read(&img).unwrap();
    let at = bytes.windows(64).position(|w| w == &data[..64]).unwrap();
    bytes[at + 5000] ^= 0x10;
    std::fs::write(&img, &bytes).unwrap();
    let out = run(&["scrub", &img]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let said = text(&out);
    assert!(
        said.contains("corrompu") && said.contains("1 erreur"),
        "{said}"
    );
    // Une copie du superbloc courant effacée est réparée, et c'est dit.
    let (dir2, img2) = image("scrub-sb");
    let mut bytes = std::fs::read(&img2).unwrap();
    let mirror = bytes.len() - 4096;
    bytes[mirror..].fill(0);
    std::fs::write(&img2, &bytes).unwrap();
    assert_eq!(run(&["check", &img2]).status.code(), Some(3));
    let out = run(&["scrub", &img2]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        text(&out).contains("1 copie de superbloc réparée"),
        "{out:?}"
    );
    assert_eq!(run(&["check", &img2]).status.code(), Some(0));
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&dir2).unwrap();
}

/// Image de `blocks` blocs construite depuis un dossier vide, dans un
/// dossier de travail propre au test.
fn empty_image(name: &str, blocks: u64) -> (PathBuf, String) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/essais-cli")
        .join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("vide")).unwrap();
    let img = dir.join("img").to_str().unwrap().to_string();
    let source = dir.join("vide");
    let out = run(&[
        "mkfs",
        source.to_str().unwrap(),
        &img,
        "--blocks",
        &blocks.to_string(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    (dir, img)
}

/// Relecture n° 2, I2 : sur un volume rempli par l'outil jusqu'au refus
/// (tout y est dans le domaine système), `rm` supprime chaque fichier.
#[test]
fn rm_empties_a_volume_filled_to_the_refusal() {
    let (dir, img) = empty_image("plein", 64);
    let zero = dir.join("zero");
    let one = dir.join("un");
    std::fs::write(&zero, b"").unwrap();
    std::fs::write(&one, [b'x'; 4096]).unwrap();
    let mut n = 0;
    while run(&["put", &img, zero.to_str().unwrap(), &format!("f{n}")])
        .status
        .success()
    {
        n += 1;
    }
    assert!(n > 20, "{n} fichiers");
    let out = run(&["put", &img, one.to_str().unwrap(), "f0"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(errors(&out).contains("plus de place"), "{out:?}");
    assert!(text(&run(&["check", &img])).contains("sain"));
    // Le refus n'a rien laissé derrière lui.
    assert!(!text(&run(&["ls", &img])).contains("partiel"));
    for i in 0..n {
        let out = run(&["rm", &img, &format!("f{i}")]);
        assert_eq!(out.status.code(), Some(0), "f{i} : {out:?}");
    }
    assert!(text(&run(&["check", &img])).contains("sain"));
    assert_eq!(text(&run(&["ls", &img])).trim(), "");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Relecture n° 2, I3 : `put` par-dessus un fichier existant garde l'ancien
/// contenu tant que le nouveau n'est pas entier, même au-delà des 32 Mio
/// où la copie se valide par tranches. Un fichier qui ne tient pas laisse
/// l'ancien intact et rien d'autre ; un fichier qui tient le remplace.
#[test]
#[cfg_attr(miri, ignore = "140 Mio écrits")]
fn put_keeps_the_old_file_until_the_new_one_is_whole() {
    let (dir, img) = empty_image("remplacer", 15_360);
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    std::fs::write(path("ancien"), vec![b'A'; 10 << 20]).unwrap();
    std::fs::write(path("trop"), vec![b'B'; 70 << 20]).unwrap();
    std::fs::write(path("neuf"), vec![b'C'; 36 << 20]).unwrap();
    let out = run(&["put", &img, &path("ancien"), "precieux"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // 70 Mio dans un volume de 60 : refusé après deux tranches validées.
    let out = run(&["put", &img, &path("trop"), "precieux"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(errors(&out).contains("plus de place"), "{out:?}");
    let kept = run(&["cat", &img, "precieux"]).stdout;
    assert!(kept.len() == 10 << 20 && kept.iter().all(|b| *b == b'A'));
    let listing = text(&run(&["ls", &img]));
    assert!(!listing.contains("partiel"), "{listing}");
    assert!(text(&run(&["check", &img])).contains("sain"));
    // Un `put` interrompu sans pouvoir nettoyer laisse un fichier partiel
    // que le suivant retire : on le simule par un fichier de ce nom.
    let out = run(&["put", &img, &path("ancien"), ".ardoise-put.partiel"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let out = run(&["put", &img, &path("neuf"), "precieux"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let now = run(&["cat", &img, "precieux"]).stdout;
    assert!(now.len() == 36 << 20 && now.iter().all(|b| *b == b'C'));
    let listing = text(&run(&["ls", &img]));
    assert!(!listing.contains("partiel"), "{listing}");
    assert!(text(&run(&["check", &img])).contains("sain"));
    // Un dossier ne se remplace pas par un fichier.
    assert_eq!(run(&["mkdir", &img, "d"]).status.code(), Some(0));
    let out = run(&["put", &img, &path("ancien"), "d"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Un volume construit au plus juste le dit : il est fait pour être lu.
#[test]
fn mkfs_says_when_a_volume_is_built_without_room_to_write() {
    let (dir, _) = image("juste");
    let source = dir.join("src").to_str().unwrap().to_string();
    let roomy = dir.join("large").to_str().unwrap().to_string();
    let tight = dir.join("juste").to_str().unwrap().to_string();
    let out = run(&["mkfs", &source, &roomy, "--blocks", "64"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!text(&out).contains("fait pour être lu"), "{out:?}");
    std::fs::write(dir.join("src/gros"), vec![7u8; 48 * 4096]).unwrap();
    let out = run(&["mkfs", &source, &tight, "--blocks", "64"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(text(&out).contains("fait pour être lu"), "{out:?}");
    // Et l'écriture y est refusée, sans rien casser.
    let out = run(&["mkdir", &tight, "d"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(errors(&out).contains("plus de place"), "{out:?}");
    assert!(text(&run(&["check", &tight])).contains("sain"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[path = "../../ardoise-core/tests/common/forge.rs"]
mod forge;

/// `detache` (0.21.8) : une entrée falsifiée hors ligne (elle désigne le
/// fichier d'un autre dossier) fait refuser `rm` ; `detache` retire la
/// seule entrée, le fichier désigné reste, le nom ressert.
#[test]
fn a_refused_entry_is_detached_by_the_tool() {
    use ardoise_core::{Budget, Filesystem, MemDevice};
    let (dir, img) = image("detache");
    let host = dir.join("src/mot");
    assert_eq!(run(&["mkdir", &img, "a"]).status.code(), Some(0));
    let out = run(&["put", &img, host.to_str().unwrap(), "a/x"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");

    let mut dev = MemDevice::from_bytes(&std::fs::read(&img).unwrap());
    let fs = Filesystem::mount(dev.clone()).unwrap();
    let b = &mut Budget::new(1 << 16);
    let (a, _) = fs.resolve(b"a", b).unwrap();
    let (mot, _) = fs.resolve(b"mot", b).unwrap();
    let (orphan, _) = fs.resolve(b"a/x", b).unwrap();
    forge::forge_entries(&mut dev, a, |entries| entries[0].object = mot);
    std::fs::write(&img, dev.to_bytes()).unwrap();

    let out = run(&["rm", &img, "a/x"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let out = run(&["detache", &img, "a/absent"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let out = run(&["detache", &img, "a/x"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(text(&out).contains("entrée retirée"), "{out:?}");
    let out = run(&["ls", &img, "a"]);
    assert_eq!((out.status.code(), text(&out).as_str()), (Some(0), ""));
    assert_eq!(run(&["cat", &img, "mot"]).stdout, b"bonjour");
    let out = run(&["put", &img, host.to_str().unwrap(), "a/x"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(run(&["cat", &img, "a/x"]).stdout, b"bonjour");
    // `libere` : l'ancien `a/x`, que `check` dit orphelin, est rendu.
    assert_ne!(run(&["check", &img]).status.code(), Some(0));
    let orphan = orphan.to_string();
    let out = run(&["libere", &img, &mot.to_string()]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(errors(&out).contains("pas un orphelin"), "{out:?}");
    let out = run(&["libere", &img, &orphan]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(text(&out).contains("libéré"), "{out:?}");
    let out = run(&["check", &img]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(run(&["libere", &img, &orphan]).status.code(), Some(2));
    assert_eq!(run(&["libere", &img, "pomme"]).status.code(), Some(2));
    std::fs::remove_dir_all(dir).unwrap();
}
