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
