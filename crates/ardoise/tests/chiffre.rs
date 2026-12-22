//! `mkfs --chiffre` et le déverrouillage de `cat` (0.19.0), de bout en
//! bout : la phrase passe par l'entrée standard, jamais par les
//! arguments, et ne paraît ni dans la sortie ni dans l'image. Phrases
//! d'essai publiques.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const PHRASE: &str = "phrase d'essai de la ligne de commande";

fn run(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ardoise"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn errors(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn an_encrypted_volume_is_made_then_unlocked_from_standard_input() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/essais-cli")
        .join(format!("chiffre-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/mot"), b"bonjour").unwrap();
    let img = dir.join("img").to_str().unwrap().to_string();
    let src = dir.join("src").to_str().unwrap().to_string();

    // Sans phrase : refusé, rien de chiffré.
    let out = run(&["mkfs", &src, &img, "--blocks", "256", "--chiffre"], "");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(errors(&out).contains("secret vide"), "{out:?}");

    let out = run(
        &["mkfs", &src, &img, "--blocks", "256", "--chiffre"],
        &format!("{PHRASE}\n"),
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let shown = text(&out);
    assert!(!shown.contains(PHRASE) && !errors(&out).contains(PHRASE));
    // La clé de secours : 16 groupes de 4 chiffres hexadécimaux.
    let key = shown
        .lines()
        .find(|l| l.len() == 79 && l.split('-').count() == 16)
        .unwrap_or_else(|| panic!("clé de secours absente : {shown}"))
        .to_string();
    let image = std::fs::read(&img).unwrap();
    assert!(!image.windows(PHRASE.len()).any(|w| w == PHRASE.as_bytes()));

    // Ce que `mkfs` range va au domaine système, en clair : lisible sans
    // secret, comme avec.
    let out = run(&["cat", &img, "mot"], "");
    assert_eq!(text(&out), "bonjour", "{out:?}");
    let out = run(&["cat", &img, "mot", "--phrase"], &format!("{PHRASE}\n"));
    assert_eq!(text(&out), "bonjour", "{out:?}");
    let out = run(&["cat", &img, "mot", "--secours"], &format!("{key}\n"));
    assert_eq!(text(&out), "bonjour", "{out:?}");
    let lower = key.to_lowercase().replace('-', " ");
    let out = run(&["cat", &img, "mot", "--secours"], &format!("{lower}\r\n"));
    assert_eq!(text(&out), "bonjour", "{out:?}");

    // Mauvais secrets : refusés, sans les répéter.
    let out = run(&["cat", &img, "mot", "--phrase"], "autre phrase\n");
    assert_eq!(out.status.code(), Some(2));
    assert!(errors(&out).contains("n'ouvre aucun"), "{out:?}");
    assert!(!errors(&out).contains("autre phrase"));
    let out = run(&["cat", &img, "mot", "--secours"], "0123\n");
    assert_eq!(out.status.code(), Some(2));
    assert!(errors(&out).contains("illisible"), "{out:?}");
    let out = run(&["cat", &img, "mot", "--cle"], "x\n");
    assert_eq!(out.status.code(), Some(2));

    // Le volume reste sain.
    let out = run(&["check", &img], "");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
