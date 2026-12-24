//! Outil hôte d'Ardoise : créer, lister, lire, modifier et vérifier une
//! image.
//!
//! ```text
//! ardoise mkfs <dossier> <image> [--blocks N] [--uuid HEX32] [--time NS] [--chiffre]
//! ardoise ls <image> [chemin]
//! ardoise cat <image> <chemin> [--phrase | --secours]
//! ardoise check <image>
//! ardoise mkdir <image> <chemin>
//! ardoise put <image> <fichier de l'hôte> <chemin>
//! ardoise rm <image> <chemin>
//! ardoise scrub <image>
//! ```
//!
//! Chaque commande qui écrit valide une génération avant de répondre :
//! interrompue, elle laisse l'image d'avant ou celle d'après. `put` valide
//! tous les 32 Mio : un fichier plus gros arrive en plusieurs générations.
//!
//! **Chiffrement** (0.19.0) : `mkfs --chiffre` lit la phrase sur l'entrée
//! standard (une ligne), chiffre le volume neuf et écrit **une fois** la
//! clé de secours sur la sortie ; les dossiers privés qu'`ardoised` y
//! créera seront chiffrés. `cat --phrase` (ou `--secours`, la clé de
//! secours en texte) lit le secret sur l'entrée standard pour lire un
//! fichier chiffré. Le secret n'est jamais affiché ni écrit ailleurs ;
//! l'aléa vient du système de l'hôte.
//!
//! Une image est une entrée hostile : l'outil s'appuie sur le cœur, qui
//! vérifie tout, et **échappe** à l'affichage tout caractère de contrôle ou
//! de direction d'un nom (un nom ne pilote pas le terminal).

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildError, BuildOptions, CheckLimits, ContentSource,
    CopyState, Dir, EntropySource, Entry, Error, Filesystem, FsWriter, IoError, MAX_LIST,
    RandomError, ScrubCursor, Secret, WriteOptions, build_with, check, default_reserve,
};
use ardoise_format::{BLOCK_SIZE, BLOCK_SIZE_U64, Block, MIN_VOLUME_BLOCKS, ObjectKind};
use ardoise_proto::{parse_recovery, recovery_text};

/// Budget d'une commande : de quoi lire 64 Gio de données vérifiées.
const COMMAND_BUDGET: u64 = 1 << 24;

/// Image sur l'hôte, lue et écrite par positions (`&self` : lecture
/// partageable).
struct FileDevice {
    file: File,
    blocks: u64,
}

impl FileDevice {
    fn open(path: &Path, write: bool) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(write).open(path)?;
        let blocks = file.metadata()?.len() / BLOCK_SIZE_U64;
        Ok(Self { file, blocks })
    }

    fn create(path: &Path, blocks: u64) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        file.set_len(blocks.saturating_mul(BLOCK_SIZE_U64))?;
        Ok(Self { file, blocks })
    }
}

impl BlockDevice for FileDevice {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_block(&self, index: u64, buf: &mut Block) -> Result<(), IoError> {
        if index >= self.blocks {
            return Err(IoError);
        }
        self.file
            .read_exact_at(buf, index.saturating_mul(BLOCK_SIZE_U64))
            .map_err(|_| IoError)
    }
}

impl BlockDeviceMut for FileDevice {
    fn write_block(&mut self, index: u64, data: &Block) -> Result<(), IoError> {
        if index >= self.blocks {
            return Err(IoError);
        }
        self.file
            .write_all_at(data, index.saturating_mul(BLOCK_SIZE_U64))
            .map_err(|_| IoError)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.file.sync_all().map_err(|_| IoError)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    let result = match args.first().map(String::as_str) {
        Some("mkfs") => mkfs(rest),
        Some("ls") => ls(rest),
        Some("cat") => cat(rest),
        Some("check") => check_cmd(rest),
        Some("mkdir") => mkdir(rest),
        Some("put") => put(rest),
        Some("rm") => rm(rest),
        Some("detache") => detach(rest),
        Some("libere") => reclaim(rest),
        Some("scrub") => scrub(rest),
        Some("--version") => say(
            &mut io::stdout().lock(),
            format_args!("ardoise {}", env!("CARGO_PKG_VERSION")),
        )
        .map(|()| ExitCode::SUCCESS),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("ardoise : {msg}");
            ExitCode::from(2)
        }
    }
}

const USAGE: &str = "usage :
  ardoise mkfs <dossier> <image> [--blocks N] [--uuid HEX32] [--time NS] [--chiffre]
               (--chiffre : phrase sur l'entrée standard, clé de secours sur la sortie)
  ardoise ls <image> [chemin]
  ardoise cat <image> <chemin> [--phrase | --secours]     (secret sur l'entrée standard)
  ardoise check <image>     (sortie : 0 sain, 1 corrompu, 2 erreur, 3 superblocs dégradés)
  ardoise mkdir <image> <chemin>
  ardoise put <image> <fichier de l'hôte> <chemin>
  ardoise rm <image> <chemin>     (fichier ou dossier vide)
  ardoise detache <image> <chemin> [--phrase | --secours]
               (retire la seule entrée, sans toucher l'objet : pour une entrée
                que rm refuse comme corrompue ; l'objet reste, check le dit)
  ardoise libere <image> <numéro d'objet> [--phrase | --secours]
               (libère un objet orphelin, que check a dit, et ce qu'il contient)
  ardoise scrub <image>     (sortie : 0 sain, 1 erreurs trouvées, 2 erreur)";

fn describe(e: Error) -> String {
    match e {
        Error::Io => "erreur d'entrée-sortie".into(),
        Error::NoValidSuperblock => "aucun superbloc valide".into(),
        Error::Corrupted {
            block,
            object,
            reason,
        } => format!("bloc {block} corrompu (objet {object}) : {reason:?}"),
        Error::NotFound => "introuvable".into(),
        Error::NotADirectory => "pas un dossier".into(),
        Error::NotAFile => "pas un fichier".into(),
        Error::InvalidName => "nom invalide".into(),
        Error::WorkLimit => "travail plafonné atteint".into(),
        Error::Unsupported => {
            "format ou fonction incompatible inconnus (volume écrit par un logiciel plus récent)"
                .into()
        }
        Error::MemoryLimit => "mémoire plafonnée atteinte".into(),
        Error::Exists => "ce nom existe déjà".into(),
        Error::NotEmpty => "le dossier n'est pas vide".into(),
        Error::NoSpace => "plus de place sur le volume".into(),
        Error::QuotaExceeded => "quota du domaine dépassé".into(),
        Error::ReadOnly => "volume en lecture seule".into(),
        Error::CrossDomain => "un dossier ne change pas de domaine de quota".into(),
        Error::InvalidMove => "un dossier ne se déplace pas dans son propre sous-arbre".into(),
        Error::TooLarge => "au-delà des limites du format".into(),
        Error::BatchTooLarge => "lot trop grand".into(),
        Error::UnknownDomain => "domaine de quota inconnu".into(),
        Error::PendingLimit => "trop de modifications en attente".into(),
        Error::Locked => {
            "contenu ou noms chiffrés, volume verrouillé (--phrase ou --secours)".into()
        }
        Error::NoEntropy => "aucun aléa : rien de chiffré ne s'écrit".into(),
        Error::Unsettled => "opération de clés d'issue incertaine : le disque n'a pas confirmé ; \
             garder l'ancienne phrase et la nouvelle"
            .into(),
        Error::Integrity { object } => {
            format!("contenu chiffré refusé (objet {object}) : modifié ou déplacé")
        }
        Error::BadSecret => "le secret n'ouvre aucun emplacement".into(),
        Error::NotEncrypted => "volume en clair".into(),
    }
}

/// L'aléa de l'hôte, pour les nonces et les clés.
struct HostEntropy(File);

impl EntropySource for HostEntropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        self.0.read_exact(out).map_err(|_| RandomError)
    }
}

fn host_entropy() -> Result<Box<dyn EntropySource>, String> {
    let f = File::open("/dev/urandom").map_err(|e| format!("aléa de l'hôte : {e}"))?;
    Ok(Box::new(HostEntropy(f)))
}

/// Chiffre le volume que `mkfs` vient de construire ; rend la clé de
/// secours.
fn encrypt_new(dev: FileDevice, time: u64, phrase: &[u8]) -> Result<[u8; 32], String> {
    let mut w = FsWriter::mount(dev, WriteOptions::default()).map_err(describe)?;
    w.set_clock(time);
    w.set_entropy(host_entropy()?).map_err(describe)?;
    w.activate(phrase).map_err(describe)
}

/// Une ligne de l'entrée standard, sans sa fin : un secret, jamais
/// affiché.
fn secret_line() -> Result<Vec<u8>, String> {
    let mut line = Vec::new();
    for byte in io::stdin().lock().bytes() {
        match byte.map_err(|e| e.to_string())? {
            b'\n' => break,
            b => line.push(b),
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.is_empty() {
        return Err("secret vide sur l'entrée standard".into());
    }
    Ok(line)
}

/// Déverrouille `fs` selon `flag` (`--phrase` ou `--secours`).
fn unlock(fs: &mut Filesystem<FileDevice>, flag: &str) -> Result<(), String> {
    let line = secret_line()?;
    let r = match flag {
        "--phrase" => fs.unlock(Secret::Passphrase(&line)),
        "--secours" => {
            let key = parse_recovery(&line).ok_or("clé de secours illisible")?;
            fs.unlock(Secret::Recovery(&key))
        }
        _ => return Err(format!("option inconnue : {flag}")),
    };
    r.map_err(describe)
}

fn mount(path: &str) -> Result<Filesystem<FileDevice>, String> {
    let dev = FileDevice::open(Path::new(path), false).map_err(|e| format!("{path} : {e}"))?;
    Filesystem::mount(dev).map_err(|e| format!("{path} : {}", describe(e)))
}

/// Caractères invisibles ou trompeurs à l'affichage : contrôles C0, C1 et
/// DEL, toute la catégorie Unicode `Cf` (format : contrôles de direction,
/// largeur nulle, U+FEFF, U+00AD, étiquettes…), `Zl` et `Zp` (U+2028,
/// U+2029) et les sélecteurs de variante.
const HIDDEN: &[(u32, u32)] = &[
    (0x00, 0x1F),
    (0x7F, 0x9F),
    (0xAD, 0xAD),
    (0x600, 0x605),
    (0x61C, 0x61C),
    (0x6DD, 0x6DD),
    (0x70F, 0x70F),
    (0x890, 0x891),
    (0x8E2, 0x8E2),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x2028, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
    (0xE0100, 0xE01EF),
];

/// Échappe un nom pour l'affichage : chaque caractère de [`HIDDEN`] et la
/// barre oblique inverse deviennent `\u{…}`.
fn escape(name: &[u8]) -> String {
    let s = String::from_utf8_lossy(name);
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let c = u32::from(ch);
        let hidden = HIDDEN.iter().any(|&(a, b)| (a..=b).contains(&c));
        if hidden || ch == '\\' {
            out.push_str(&format!("\\u{{{c:x}}}"));
        } else {
            out.push(ch);
        }
    }
    out
}

fn ls(args: &[String]) -> Result<ExitCode, String> {
    let image = args.first().ok_or(USAGE)?;
    let path = args.get(1).map_or("", String::as_str);
    let fs = mount(image)?;
    let mut budget = Budget::new(COMMAND_BUDGET);
    let (dir, kind) = fs
        .resolve(path.as_bytes(), &mut budget)
        .map_err(|e| format!("{path} : {}", describe(e)))?;
    let mut out = io::stdout().lock();
    if kind != ObjectKind::Directory {
        let st = fs.stat(dir, &mut budget).map_err(describe)?;
        writeln!(out, "-  {:>12}  {}", st.size, escape(path.as_bytes()))
            .map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut after: Option<Vec<u8>> = None;
    loop {
        let page = fs
            .list(dir, after.as_deref(), MAX_LIST, &mut budget)
            .map_err(describe)?;
        let Some(last) = page.last() else { break };
        after = Some(last.name.clone());
        for e in &page {
            let (mark, size) = match e.kind {
                ObjectKind::Directory => ('d', String::new()),
                _ => match fs.stat(e.object, &mut budget) {
                    Ok(st) => ('-', st.size.to_string()),
                    Err(err) => ('?', describe(err)),
                },
            };
            writeln!(out, "{mark}  {size:>12}  {}", escape(&e.name)).map_err(|e| e.to_string())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cat(args: &[String]) -> Result<ExitCode, String> {
    let (Some(image), Some(path)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let mut fs = mount(image)?;
    if let Some(flag) = args.get(2) {
        unlock(&mut fs, flag)?;
    }
    if args.len() > 3 {
        return Err(USAGE.into());
    }
    let mut budget = Budget::new(COMMAND_BUDGET);
    let (id, _) = fs
        .resolve(path.as_bytes(), &mut budget)
        .map_err(|e| format!("{path} : {}", describe(e)))?;
    let mut out = io::stdout().lock();
    let mut buf = vec![0u8; 1 << 20];
    let mut offset = 0u64;
    loop {
        // Un budget par lecture : un fichier sain de toute taille se lit.
        let n = fs
            .read_at(id, offset, &mut buf, &mut Budget::new(COMMAND_BUDGET))
            .map_err(|e| format!("{path} : {}", describe(e)))?;
        if n == 0 {
            break;
        }
        out.write_all(buf.get(..n).unwrap_or(&[]))
            .map_err(|e| e.to_string())?;
        offset = offset.saturating_add(n as u64);
    }
    Ok(ExitCode::SUCCESS)
}

/// Écrit une ligne ; une sortie fermée (tube) devient une erreur, jamais
/// une panique.
fn say(out: &mut impl Write, line: std::fmt::Arguments<'_>) -> Result<(), String> {
    writeln!(out, "{line}").map_err(|e| format!("sortie : {e}"))
}

fn check_cmd(args: &[String]) -> Result<ExitCode, String> {
    let image = args.first().ok_or(USAGE)?;
    let fs = mount(image)?;
    let sb = fs.superblock();
    let mut out = io::stdout().lock();
    say(
        &mut out,
        format_args!(
            "volume : {} blocs, génération {}, {} blocs utilisés, réserve {}",
            sb.total_blocks, sb.generation, sb.used_blocks, sb.reserved_blocks
        ),
    )?;
    let names = [
        "0 (case 0)",
        "1 (case 1)",
        "N-2 (miroir 0)",
        "N-1 (miroir 1)",
    ];
    for (name, state) in names.iter().zip(fs.report().copies) {
        let s = match state {
            CopyState::Empty => "vide".to_string(),
            CopyState::Valid(g) => format!("valide, génération {g}"),
            CopyState::Invalid(e) => format!("refusé : {e:?}"),
            CopyState::Io => "illisible".to_string(),
        };
        say(&mut out, format_args!("superbloc {name} : {s}"))?;
    }
    let degraded = fs.report().degraded();
    if degraded {
        say(
            &mut out,
            format_args!("attention : copies de superbloc dégradées (à réparer par scrub)"),
        )?;
    }
    let r = check(&fs, &CheckLimits::default());
    say(
        &mut out,
        format_args!(
            "{} objets, {} fichiers, {} dossiers, {} octets, {} blocs atteints, {} blocs lus",
            r.objects, r.files, r.directories, r.bytes, r.used_blocks, r.blocks_read
        ),
    )?;
    for e in &r.errors {
        say(&mut out, format_args!("erreur : {}", describe(*e)))?;
    }
    if r.truncated {
        say(&mut out, format_args!("(d'autres erreurs ont été tues)"))?;
    }
    // 0 sain ; 1 arbre corrompu ; 3 arbre sain, superblocs dégradés.
    Ok(if !r.errors.is_empty() {
        ExitCode::from(1)
    } else if degraded {
        say(&mut out, format_args!("arbre sain, superblocs dégradés"))?;
        ExitCode::from(3)
    } else {
        say(&mut out, format_args!("sain"))?;
        ExitCode::SUCCESS
    })
}

/// Contenus des fichiers de l'hôte, lus au moment de les écrire
/// (relecture n° 1, m1) : la clé d'un contenu est son indice dans `paths`.
struct HostFiles {
    paths: Vec<PathBuf>,
    /// Dernier fichier ouvert (les morceaux d'un fichier se suivent).
    open: Option<(u64, File)>,
}

impl ContentSource for HostFiles {
    fn read(&mut self, key: u64, offset: u64, buf: &mut [u8]) -> Result<(), BuildError> {
        if self.open.as_ref().is_none_or(|(k, _)| *k != key) {
            let path = usize::try_from(key)
                .ok()
                .and_then(|i| self.paths.get(i))
                .ok_or(BuildError::Io)?;
            self.open = Some((key, File::open(path).map_err(|_| BuildError::Io)?));
        }
        let (_, f) = self.open.as_ref().ok_or(BuildError::Io)?;
        // Un fichier raccourci depuis l'inventaire échoue ici (fin de
        // fichier) ; un fichier allongé est pris à sa taille d'inventaire.
        f.read_exact_at(buf, offset).map_err(|_| BuildError::Io)
    }
}

/// Lit une arborescence de l'hôte, sans suivre les liens symboliques
/// (refusés : Ardoise n'en a pas), par une pile explicite. Seuls noms et
/// tailles sont gardés ; les contenus sont lus par `HostFiles`.
fn read_tree(root: &Path) -> Result<(Dir, HostFiles, u64), String> {
    let mut stats = 0u64;
    let mut out = Dir::new();
    let mut paths = Vec::new();
    // Pile de (chemin sur l'hôte, chemin des noms depuis la racine).
    let mut stack: Vec<(PathBuf, Vec<Vec<u8>>)> = vec![(root.to_path_buf(), Vec::new())];
    while let Some((dir, names)) = stack.pop() {
        let mut target = &mut out;
        for n in &names {
            target = match target.entries.get_mut(n) {
                Some(Entry::Dir(d)) => d,
                _ => return Err("arborescence incohérente".into()),
            };
        }
        let mut entries: BTreeMap<Vec<u8>, Entry> = BTreeMap::new();
        let rd = std::fs::read_dir(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
        for item in rd {
            let item = item.map_err(|e| e.to_string())?;
            let name = item.file_name().into_encoded_bytes();
            let ty = item.file_type().map_err(|e| e.to_string())?;
            let path = item.path();
            if ty.is_symlink() {
                return Err(format!("{} : lien symbolique refusé", path.display()));
            } else if ty.is_dir() {
                entries.insert(name.clone(), Entry::Dir(Dir::new()));
                let mut sub = names.clone();
                sub.push(name);
                stack.push((path, sub));
            } else if ty.is_file() {
                let size = item
                    .metadata()
                    .map_err(|e| format!("{} : {e}", path.display()))?
                    .len();
                stats = stats
                    .saturating_add(1)
                    .saturating_add(size.div_ceil(BLOCK_SIZE_U64));
                let key = paths.len() as u64;
                paths.push(path);
                entries.insert(name, Entry::Stream { size, key });
            } else {
                return Err(format!("{} : type de fichier refusé", path.display()));
            }
            stats = stats.saturating_add(1);
        }
        target.entries = entries;
    }
    Ok((out, HostFiles { paths, open: None }, stats))
}

fn parse_hex16(s: &str) -> Result<[u8; 16], String> {
    if s.len() != 32 {
        return Err("--uuid : 32 chiffres hexadécimaux".into());
    }
    let mut out = [0u8; 16];
    for (b, pair) in out.iter_mut().zip(s.as_bytes().chunks_exact(2)) {
        let pair = std::str::from_utf8(pair).map_err(|e| e.to_string())?;
        *b = u8::from_str_radix(pair, 16).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

fn random_uuid() -> Result<[u8; 16], String> {
    let mut u = [0u8; 16];
    let f = File::open("/dev/urandom").map_err(|e| e.to_string())?;
    f.read_exact_at(&mut u, 0).map_err(|e| e.to_string())?;
    Ok(u)
}

fn mkfs(args: &[String]) -> Result<ExitCode, String> {
    let (Some(src), Some(image)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let mut blocks: Option<u64> = None;
    let mut uuid: Option<[u8; 16]> = None;
    let mut time: Option<u64> = None;
    let mut encrypt = false;
    let mut rest = args.get(2..).unwrap_or(&[]).iter();
    while let Some(flag) = rest.next() {
        if flag == "--chiffre" {
            encrypt = true;
            continue;
        }
        let value = rest.next().ok_or(format!("{flag} : valeur manquante"))?;
        match flag.as_str() {
            "--blocks" => blocks = Some(value.parse().map_err(|_| "--blocks : entier attendu")?),
            "--uuid" => uuid = Some(parse_hex16(value)?),
            "--time" => time = Some(value.parse().map_err(|_| "--time : entier attendu")?),
            _ => return Err(format!("option inconnue : {flag}")),
        }
    }
    let (tree, mut files, estimate) = read_tree(Path::new(src))?;
    // Estimation : blocs nécessaires, plus un quart, plus la réserve.
    let total = blocks.unwrap_or_else(|| {
        let need = estimate
            .saturating_add(estimate / 4)
            .saturating_add(MIN_VOLUME_BLOCKS);
        need.saturating_add(default_reserve(need.saturating_mul(2)))
    });
    let time = match time.or_else(|| {
        std::env::var("SOURCE_DATE_EPOCH")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|s| s.saturating_mul(1_000_000_000))
    }) {
        Some(t) => t,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos()
            .try_into()
            .unwrap_or(u64::MAX),
    };
    let uuid = match uuid {
        Some(u) => u,
        None => random_uuid()?,
    };
    // La phrase avant l'image : sans elle, rien n'est créé.
    let phrase = if encrypt { Some(secret_line()?) } else { None };
    let mut dev =
        FileDevice::create(Path::new(image), total).map_err(|e| format!("{image} : {e}"))?;
    let report = build_with(
        &mut dev,
        &tree,
        &BuildOptions {
            total_blocks: total,
            uuid,
            time,
            reserved_blocks: None,
        },
        &mut files,
    )
    .map_err(|e| {
        let _ = std::fs::remove_file(image);
        format!("{image} : {e:?}")
    })?;
    let out = &mut io::stdout().lock();
    say(
        out,
        format_args!(
            "{image} : {total} blocs ({} Kio), {} objets, {} blocs utilisés",
            total.saturating_mul(BLOCK_SIZE as u64) / 1024,
            report.objects,
            report.used_blocks
        ),
    )?;
    if let Some(phrase) = phrase {
        // Un volume qui devait être chiffré et ne l'est pas n'est pas
        // laissé derrière.
        let key = encrypt_new(dev, time, &phrase).map_err(|e| {
            let _ = std::fs::remove_file(image);
            format!("{image} : {e}")
        })?;
        say(
            out,
            format_args!("{image} : chiffré ; clé de secours, à garder hors de la machine :"),
        )?;
        let text = recovery_text(&key);
        say(out, format_args!("{}", String::from_utf8_lossy(&text)))?;
    }
    let free = total.saturating_sub(report.used_blocks);
    if free < report.floor_blocks {
        say(
            out,
            format_args!(
                "{image} : {free} blocs libres pour un plancher de {} : volume fait pour être lu, \
                 toute écriture y sera refusée",
                report.floor_blocks
            ),
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `put` valide tous les 32 Mio écrits : la moitié du plafond des
/// modifications en attente.
const PUT_SYNC_BYTES: u64 = 32 << 20;

/// Monte l'image en écriture, à l'heure de l'hôte.
fn writer(path: &str) -> Result<FsWriter<FileDevice>, String> {
    let dev = FileDevice::open(Path::new(path), true).map_err(|e| format!("{path} : {e}"))?;
    let mut w = FsWriter::mount(dev, WriteOptions::default())
        .map_err(|e| format!("{path} : {}", describe(e)))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    w.set_clock(now);
    Ok(w)
}

/// Dossier parent (résolu) et dernier composant de `path`.
fn parent<'a>(w: &FsWriter<FileDevice>, path: &'a str) -> Result<(u64, &'a [u8]), String> {
    let path = path.trim_end_matches('/');
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (id, _) = w
        .resolve(dir.as_bytes(), &mut Budget::new(COMMAND_BUDGET))
        .map_err(|e| format!("{dir} : {}", describe(e)))?;
    Ok((id, name.as_bytes()))
}

/// Valide et dit la génération écrite.
fn commit(w: &mut FsWriter<FileDevice>, what: std::fmt::Arguments<'_>) -> Result<ExitCode, String> {
    let report = w.sync().map_err(describe)?;
    say(
        &mut io::stdout().lock(),
        format_args!(
            "{what} : génération {}, {} blocs écrits",
            report.generation, report.blocks_written
        ),
    )?;
    Ok(ExitCode::SUCCESS)
}

fn mkdir(args: &[String]) -> Result<ExitCode, String> {
    let (Some(image), Some(path)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let mut w = writer(image)?;
    let (dir, name) = parent(&w, path)?;
    w.create(
        dir,
        name,
        ObjectKind::Directory,
        &mut Budget::new(COMMAND_BUDGET),
    )
    .map_err(|e| format!("{path} : {}", describe(e)))?;
    commit(&mut w, format_args!("dossier créé"))
}

fn rm(args: &[String]) -> Result<ExitCode, String> {
    let (Some(image), Some(path)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let mut w = writer(image)?;
    let (dir, name) = parent(&w, path)?;
    w.remove(dir, name, &mut Budget::new(COMMAND_BUDGET))
        .map_err(|e| format!("{path} : {}", describe(e)))?;
    commit(&mut w, format_args!("supprimé"))
}

/// Retire la seule entrée `chemin`, sans rien exiger de l'objet qu'elle
/// désigne ni le toucher (relecture de la 0.21.7, m4) : une entrée
/// falsifiée hors ligne fait refuser `rm`, `put` et `mkdir` sur ce nom.
fn detach(args: &[String]) -> Result<ExitCode, String> {
    let (Some(image), Some(path)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let mut w = writer(image)?;
    unlock_writer(&mut w, args.get(2))?;
    let (dir, name) = parent(&w, path)?;
    w.detach(dir, name, &mut Budget::new(COMMAND_BUDGET))
        .map_err(|e| format!("{path} : {}", describe(e)))?;
    commit(
        &mut w,
        format_args!("entrée retirée (l'objet désigné reste : `ardoise check` le dira)"),
    )
}

/// Déverrouille l'écrivain `w` si `flag` le demande.
fn unlock_writer(w: &mut FsWriter<FileDevice>, flag: Option<&String>) -> Result<(), String> {
    let Some(flag) = flag else {
        return Ok(());
    };
    let line = secret_line()?;
    match flag.as_str() {
        "--phrase" => w.unlock(Secret::Passphrase(&line)),
        "--secours" => {
            let key = parse_recovery(&line).ok_or("clé de secours illisible")?;
            w.unlock(Secret::Recovery(&key))
        }
        _ => return Err(format!("option inconnue : {flag}")),
    }
    .map_err(describe)
}

/// Libère l'objet orphelin de numéro donné (celui que `check` affiche) et
/// ce qu'il contient : la suite de `detache`, qui laisse l'objet compté à
/// son domaine (troisième relecture de la 0.21.8, m7).
fn reclaim(args: &[String]) -> Result<ExitCode, String> {
    let (Some(image), Some(id)) = (args.first(), args.get(1)) else {
        return Err(USAGE.into());
    };
    let id: u64 = id
        .parse()
        .map_err(|_| format!("numéro d'objet illisible : {id}"))?;
    let mut w = writer(image)?;
    unlock_writer(&mut w, args.get(2))?;
    w.reclaim(id, &mut Budget::new(COMMAND_BUDGET))
        .map_err(|e| match e {
            ardoise_core::Error::Exists => {
                format!("objet {id} : son dossier le nomme encore, ce n'est pas un orphelin (rm)")
            }
            e => format!("objet {id} : {}", describe(e)),
        })?;
    commit(&mut w, format_args!("objet {id} libéré"))
}

/// Nom sous lequel `put` écrit avant de renommer : le fichier n'apparaît
/// sous son nom, et ne remplace l'ancien, qu'une fois entier.
const PUT_PARTIAL: &[u8] = b".ardoise-put.partiel";

/// Retire ce qu'un `put` interrompu a laissé ; dit s'il y avait quelque
/// chose. Une suppression validée seule passe même sur un volume plein.
fn drop_partial(w: &mut FsWriter<FileDevice>, dir: u64) -> Result<bool, Error> {
    let budget = &mut Budget::new(COMMAND_BUDGET);
    match w.remove(dir, PUT_PARTIAL, budget) {
        Ok(()) => w.sync().map(|_| true),
        Err(Error::NotFound) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Copie `src` dans un fichier neuf `PUT_PARTIAL` de `dir`, validé tous
/// les 32 Mio, puis le renomme en `name` ; rend la taille écrite.
fn put_whole(
    w: &mut FsWriter<FileDevice>,
    src: &mut File,
    dir: u64,
    name: &[u8],
) -> Result<u64, String> {
    let budget = || Budget::new(COMMAND_BUDGET);
    let id = w
        .create(dir, PUT_PARTIAL, ObjectKind::File, &mut budget())
        .map_err(describe)?;
    let mut buf = vec![0u8; 1 << 20];
    let (mut offset, mut pending) = (0u64, 0u64);
    loop {
        let n = src.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        w.write_at(id, offset, buf.get(..n).unwrap_or(&[]), &mut budget())
            .map_err(describe)?;
        offset = offset.saturating_add(n as u64);
        pending = pending.saturating_add(n as u64);
        if pending >= PUT_SYNC_BYTES {
            w.sync().map_err(describe)?;
            pending = 0;
        }
    }
    w.rename((dir, PUT_PARTIAL), (dir, name), true, &mut budget())
        .map_err(describe)?;
    Ok(offset)
}

fn put(args: &[String]) -> Result<ExitCode, String> {
    let (Some(image), Some(host), Some(path)) = (args.first(), args.get(1), args.get(2)) else {
        return Err(USAGE.into());
    };
    let mut src = File::open(host).map_err(|e| format!("{host} : {e}"))?;
    let mut w = writer(image)?;
    let (dir, name) = parent(&w, path)?;
    let fail = |e| format!("{path} : {}", describe(e));
    match w.lookup(dir, name, &mut Budget::new(COMMAND_BUDGET)) {
        Ok((_, ObjectKind::File)) | Err(Error::NotFound) => {}
        Ok(_) => return Err(fail(Error::NotAFile)),
        Err(e) => return Err(fail(e)),
    }
    drop_partial(&mut w, dir).map_err(fail)?;
    // Le fichier s'écrit à côté puis prend son nom dans la validation
    // finale : jusque-là, un fichier déjà présent garde son contenu.
    match put_whole(&mut w, &mut src, dir, name) {
        Ok(size) => commit(&mut w, format_args!("{size} octets écrits")),
        Err(e) => {
            // Rien du fichier incomplet ne reste, pas même en attente.
            let cleaned = w.discard().and_then(|()| drop_partial(&mut w, dir));
            let left = if cleaned.is_ok() {
                ""
            } else {
                " (un fichier incomplet reste sous le nom .ardoise-put.partiel)"
            };
            Err(format!("{path} : {e}{left}"))
        }
    }
}

fn scrub(args: &[String]) -> Result<ExitCode, String> {
    let image = args.first().ok_or(USAGE)?;
    let mut w = writer(image)?;
    let mut out = io::stdout().lock();
    let mut cursor = ScrubCursor::default();
    let (mut read, mut errors, mut repaired) = (0u64, 0u64, 0u64);
    loop {
        let step = w.scrub_step(&mut cursor);
        read = read.saturating_add(step.blocks_read);
        repaired = repaired.saturating_add(u64::from(step.repaired));
        errors = errors.saturating_add(step.errors.len() as u64);
        for e in step.errors {
            say(&mut out, format_args!("{}", describe(e)))?;
        }
        if step.truncated {
            say(&mut out, format_args!("… d'autres erreurs sont tues"))?;
            errors = errors.saturating_add(1);
        }
        if step.done {
            break;
        }
    }
    say(&mut out, format_args!("{read} blocs relus"))?;
    if repaired > 0 {
        let s = if repaired > 1 { "s" } else { "" };
        say(
            &mut out,
            format_args!("{repaired} copie{s} de superbloc réparée{s}"),
        )?;
    }
    if errors > 0 {
        let s = if errors > 1 { "s" } else { "" };
        say(&mut out, format_args!("{errors} erreur{s}"))?;
        return Ok(ExitCode::from(1));
    }
    say(&mut out, format_args!("sain"))?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::{ContentSource, Entry, escape, read_tree};

    /// Relecture n° 1, m1 : l'inventaire ne lit aucun contenu (un fichier
    /// creux de 8 Gio est inventorié sans mémoire), et les contenus se
    /// lisent ensuite par morceaux, à leur place.
    #[test]
    fn the_inventory_keeps_names_and_sizes_only() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/essais-mkfs")
            .join(format!("{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sous")).unwrap();
        let big = std::fs::File::create(dir.join("creux")).unwrap();
        big.set_len(8 << 30).unwrap();
        std::fs::write(dir.join("sous/petit"), b"bonjour").unwrap();
        let (tree, mut files, estimate) = read_tree(&dir).unwrap();
        let Some(Entry::Stream { size, key }) = tree.entries.get(&b"creux"[..]) else {
            panic!("{tree:?}");
        };
        assert_eq!(*size, 8 << 30);
        assert!(estimate > (8 << 30) / 4096);
        let mut buf = [1u8; 4];
        files.read(*key, (8 << 30) - 4, &mut buf).unwrap();
        assert_eq!(buf, [0; 4]);
        let Some(Entry::Dir(sous)) = tree.entries.get(&b"sous"[..]) else {
            panic!("{tree:?}");
        };
        let Some(Entry::Stream { size: 7, key }) = sous.entries.get(&b"petit"[..]) else {
            panic!("{sous:?}");
        };
        let mut buf = [0u8; 3];
        files.read(*key, 4, &mut buf).unwrap();
        assert_eq!(&buf, b"our");
        // Au-delà de la fin : erreur, pas de zéros inventés.
        assert!(files.read(*key, 6, &mut buf).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invisible_and_misleading_characters_are_escaped() {
        for c in [
            '\u{0}',
            '\u{1f}',
            '\u{7f}',
            '\u{9f}',
            '\u{ad}',
            '\u{61c}',
            '\u{200b}',
            '\u{200d}',
            '\u{200e}',
            '\u{2028}',
            '\u{2029}',
            '\u{202e}',
            '\u{2066}',
            '\u{fe0f}',
            '\u{feff}',
            '\u{e0041}',
            '\u{e0100}',
        ] {
            let s = c.to_string();
            assert_eq!(escape(s.as_bytes()), format!("\\u{{{:x}}}", u32::from(c)));
        }
        assert_eq!(escape("été/\\".as_bytes()), "été/\\u{5c}");
    }
}
