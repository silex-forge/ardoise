//! La table des clients (0.17.0) : ce que l'assemblage dit de chaque
//! appelant d'`init`, lu avant de servir.
//!
//! Basalte étiquette la poignée `endpoint:<service>` de chaque client par
//! son **rang dans le manifeste** ; le client ne peut pas la changer
//! (étiqueter demande `RECEIVE` ou `MANAGE` sur le point de réception).
//! Le service ignore le manifeste : l'assemblage, qui l'écrit, lui donne
//! pour chaque rang un **nom** et un **espace**. Le nom désigne le dossier
//! privé, `prive/<nom>` : nommé et non numéroté, il ne passe pas à un autre
//! service quand le manifeste est réordonné et la table refaite.
//!
//! Forme, stricte, sans blanc : des entrées séparées par `;`, chacune
//! `rang:nom:espace:quota[:fichier,fichier…]`. Le rang est un entier décimal
//! sans zéro de tête, au-dessous du bit des poignées dérivées ; le nom et
//! les fichiers, des noms du protocole ; l'espace, `partage` (le dossier
//! partagé `home`, et le dossier privé par une poignée, demande 15) ou
//! `prive` (le dossier privé seul, comme racine). Le quota (0.18.0),
//! `<taille>/<nombre>` : la taille en octets, décimale, suivie au plus d'un
//! `K`, `M` ou `G` (puissances de 1 024), au plus 1 Tio ; le nombre de
//! fichiers et dossiers, au plus un million ; ni l'un ni l'autre nul, ni
//! zéro de tête. Les fichiers sont ceux à reprendre de `home` dans le
//! dossier privé (voir `Server::adopt`). L'espace suivi de `+cles`
//! (0.19.0) désigne le client des clés : lui seul active le chiffrement,
//! déverrouille, change la phrase et tourne la clé maîtresse ; un seul
//! client au plus. Un rang ou un nom deux fois, une entrée douteuse :
//! toute la table est refusée.

use alloc::vec::Vec;

use ardoise_proto::valid_name;

use crate::{DERIVED, GRANTS_MAX};

/// Le dossier partagé, à la racine du volume.
pub const SHARED_DIR: &[u8] = b"home";
/// Le dossier des dossiers privés, à la racine du volume.
pub const PRIVATE_DIR: &[u8] = b"prive";
/// Fichiers à reprendre par client, au plus.
pub const ADOPT_MAX: usize = 4;
/// Quota d'octets d'un client, au plus : 1 Tio.
pub const QUOTA_BYTES_MAX: u64 = 1 << 40;
/// Quota de fichiers (et dossiers) d'un client, au plus.
pub const QUOTA_OBJECTS_MAX: u64 = 1_000_000;

/// Ce qu'un client peut ranger sur le volume (0.18.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    /// Octets, comptés en blocs de 4 Kio, métadonnées comprises.
    pub bytes: u64,
    /// Fichiers et dossiers.
    pub objects: u64,
}

/// Ce qu'un client atteint par la poignée que lui donne `init`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    /// Le dossier partagé `home`, en écriture ; son dossier privé par une
    /// poignée (demande 15).
    Shared,
    /// Son dossier privé seul, comme racine.
    Private,
}

/// Un client de la table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission<'a> {
    /// Son étiquette : son rang dans le manifeste.
    pub caller: u64,
    /// Son nom : celui de son dossier privé.
    pub name: &'a [u8],
    /// Ce qu'il atteint.
    pub space: Space,
    /// Ce qu'il peut ranger.
    pub quota: Quota,
    /// Les fichiers de `home` à reprendre dans son dossier privé.
    pub adopt: Vec<&'a [u8]>,
    /// Est-ce le client des clés (`+cles`) ?
    pub keys: bool,
}

/// Refus d'une table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableError {
    /// Aucune entrée.
    Empty,
    /// Entrée vide, ou d'un nombre de champs inattendu.
    Syntax,
    /// Rang illisible, ou qui porte le bit des poignées dérivées.
    Caller,
    /// Nom ou fichier qui n'est pas un nom du protocole, ou client nommé
    /// `home` ou `prive` (les noms du compte commun et du dossier des
    /// dossiers privés, 0.21.8).
    Name,
    /// Espace inconnu.
    Space,
    /// Quota absent, illisible, nul ou au-delà des bornes.
    Quota,
    /// Rang, nom ou fichier répété.
    Duplicate,
    /// Plus de [`GRANTS_MAX`] clients, ou de [`ADOPT_MAX`] fichiers.
    Full,
    /// Plus d'un client des clés.
    Keys,
}

/// Lit la table `text` ; voir le module pour sa forme.
///
/// # Errors
/// Voir [`TableError`].
pub fn parse_table(text: &[u8]) -> Result<Vec<Admission<'_>>, TableError> {
    if text.is_empty() {
        return Err(TableError::Empty);
    }
    let mut table: Vec<Admission<'_>> = Vec::new();
    for entry in text.split(|&b| b == b';') {
        let admission = parse_entry(entry)?;
        if table
            .iter()
            .any(|a| a.caller == admission.caller || a.name == admission.name)
        {
            return Err(TableError::Duplicate);
        }
        if admission.keys && table.iter().any(|a| a.keys) {
            return Err(TableError::Keys);
        }
        if table.len() >= GRANTS_MAX {
            return Err(TableError::Full);
        }
        table.push(admission);
    }
    Ok(table)
}

fn parse_entry(entry: &[u8]) -> Result<Admission<'_>, TableError> {
    let mut fields = entry.split(|&b| b == b':');
    let (Some(caller), Some(name), Some(space), Some(quota)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(TableError::Syntax);
    };
    let files = fields.next();
    if fields.next().is_some() {
        return Err(TableError::Syntax);
    }
    let caller = parse_caller(caller)?;
    // `home` est le nom sous lequel le compte commun est lié (son
    // propriétaire, le lien de son dossier) : un client de ce nom les
    // aurait aussi. `prive` tient les dossiers privés (troisième relecture
    // de la 0.21.8, m1).
    if !valid_name(name) || name == crate::SHARED_DIR || name == crate::PRIVATE_DIR {
        return Err(TableError::Name);
    }
    let (space, keys) = match space.strip_suffix(b"+cles") {
        Some(space) => (space, true),
        None => (space, false),
    };
    let space = match space {
        b"partage" => Space::Shared,
        b"prive" => Space::Private,
        _ => return Err(TableError::Space),
    };
    let quota = parse_quota(quota).ok_or(TableError::Quota)?;
    let mut adopt: Vec<&[u8]> = Vec::new();
    if let Some(files) = files {
        for file in files.split(|&b| b == b',') {
            if !valid_name(file) {
                return Err(TableError::Name);
            }
            if adopt.contains(&file) {
                return Err(TableError::Duplicate);
            }
            if adopt.len() >= ADOPT_MAX {
                return Err(TableError::Full);
            }
            adopt.push(file);
        }
    }
    Ok(Admission {
        caller,
        name,
        space,
        quota,
        adopt,
        keys,
    })
}

/// Un quota : `<taille>[K|M|G]/<nombre>`.
fn parse_quota(text: &[u8]) -> Option<Quota> {
    let at = text.iter().position(|&b| b == b'/')?;
    let (size, objects) = (text.get(..at)?, text.get(at.checked_add(1)?..)?);
    let (digits, shift) = match size.split_last()? {
        (b'K', rest) => (rest, 10),
        (b'M', rest) => (rest, 20),
        (b'G', rest) => (rest, 30),
        _ => (size, 0),
    };
    let bytes = decimal(digits)?.checked_mul(1u64.checked_shl(shift)?)?;
    let objects = decimal(objects)?;
    let fits = (1..=QUOTA_BYTES_MAX).contains(&bytes) && (1..=QUOTA_OBJECTS_MAX).contains(&objects);
    fits.then_some(Quota { bytes, objects })
}

/// Un entier décimal sans zéro de tête ni signe.
fn decimal(text: &[u8]) -> Option<u64> {
    if text.is_empty() || (text.len() > 1 && text.first() == Some(&b'0')) {
        return None;
    }
    text.iter().try_fold(0u64, |value, &digit| {
        if !digit.is_ascii_digit() {
            return None;
        }
        value
            .checked_mul(10)?
            .checked_add(u64::from(digit.wrapping_sub(b'0')))
    })
}

/// Un rang : chiffres décimaux, sans zéro de tête, sans le bit
/// [`DERIVED`].
fn parse_caller(text: &[u8]) -> Result<u64, TableError> {
    let value = decimal(text).ok_or(TableError::Caller)?;
    if value & DERIVED != 0 {
        return Err(TableError::Caller);
    }
    Ok(value)
}

/// Ce qu'a fait la reprise d'un fichier de `home`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adoption {
    /// Déplacé dans le dossier privé (un renommage : tout ou rien).
    Moved,
    /// Absent de `home` : rien à reprendre.
    Absent,
    /// Présent des deux côtés : rien ne bouge, rien n'est écrasé ; celui
    /// de `home` reste où il est, à régler à la main.
    Kept,
}
