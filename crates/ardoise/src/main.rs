//! Outil hôte d'Ardoise : créer, lister, lire et vérifier une image.
//!
//! ```text
//! ardoise mkfs <dossier> <image> [--blocks N] [--uuid HEX32] [--time NS]
//! ardoise ls <image> [chemin]
//! ardoise cat <image> <chemin>
//! ardoise check <image>
//! ```
//!
//! Une image est une entrée hostile : l'outil s'appuie sur le cœur, qui
//! vérifie tout, et **échappe** à l'affichage tout caractère de contrôle ou
//! de direction d'un nom (un nom ne pilote pas le terminal).

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use ardoise_core::{
    BlockDevice, BlockDeviceMut, Budget, BuildError, BuildOptions, CheckLimits, ContentSource,
    CopyState, Dir, Entry, Error, Filesystem, IoError, MAX_LIST, build_with, check,
    default_reserve,
};
use ardoise_format::{BLOCK_SIZE, BLOCK_SIZE_U64, Block, MIN_VOLUME_BLOCKS, ObjectKind};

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
  ardoise mkfs <dossier> <image> [--blocks N] [--uuid HEX32] [--time NS]
  ardoise ls <image> [chemin]
  ardoise cat <image> <chemin>
  ardoise check <image>     (sortie : 0 sain, 1 corrompu, 2 erreur, 3 superblocs dégradés)";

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
    }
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
    let fs = mount(image)?;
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
    let mut rest = args.get(2..).unwrap_or(&[]).iter();
    while let Some(flag) = rest.next() {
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
    say(
        &mut io::stdout().lock(),
        format_args!(
            "{image} : {total} blocs ({} Kio), {} objets, {} blocs utilisés",
            total.saturating_mul(BLOCK_SIZE as u64) / 1024,
            report.objects,
            report.used_blocks
        ),
    )?;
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
