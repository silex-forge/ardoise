//! La ligne de commande ne panique jamais sur une sortie fermée (un tube
//! vers `head` qui se ferme tôt) : elle le dit sur l'erreur standard et
//! rend le code 2 ; sortie ouverte, chaque commande répond.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Stdio};

fn run_into_closed_pipe(args: &[&str]) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    // Lecteur fermé avant le lancement : toute écriture échoue (EPIPE).
    drop(reader);
    Command::new(env!("CARGO_BIN_EXE_ardoise"))
        .args(args)
        .stdout(Stdio::from(writer))
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn a_closed_output_is_an_error_not_a_panic() {
    let image = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vecteurs/reference.img"
    );
    for args in [
        vec!["--version"],
        vec!["check", image],
        vec!["ls", image],
        vec!["cat", image, "bonjour.txt"],
    ] {
        let out = run_into_closed_pipe(&args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?} : {err}");
        assert_eq!(out.status.code(), Some(2), "{args:?} : {err}");
    }
}

/// Les mêmes commandes, sortie ouverte : `--version`, `mkfs` d'un dossier
/// puis `check` et `cat` de l'image produite.
#[test]
fn commands_answer_on_an_open_output() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ardoise"))
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        concat!("ardoise ", env!("CARGO_PKG_VERSION"))
    );
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/essais-cli")
        .join(format!("{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/mot"), b"bonjour").unwrap();
    let (src, img) = (dir.join("src"), dir.join("img"));
    let out = run(&["mkfs", src.to_str().unwrap(), img.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let out = run(&["check", img.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).ends_with("sain\n"));
    let out = run(&["cat", img.to_str().unwrap(), "mot"]);
    assert_eq!(out.stdout, b"bonjour");
    std::fs::remove_dir_all(&dir).unwrap();
}
