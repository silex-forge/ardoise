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
//! `rang:nom:espace[:fichier,fichier…]`. Le rang est un entier décimal sans
//! zéro de tête, au-dessous du bit des poignées dérivées ; le nom et les
//! fichiers, des noms du protocole ; l'espace, `partage` (le dossier
//! partagé `home`, et le dossier privé par une poignée, demande 15) ou
//! `prive` (le dossier privé seul, comme racine). Les fichiers sont ceux à
//! reprendre de `home` dans le dossier privé (voir `Server::adopt`). Un
//! rang ou un nom deux fois, une entrée douteuse : toute la table est
//! refusée.

use alloc::vec::Vec;

use ardoise_proto::valid_name;

use crate::{DERIVED, GRANTS_MAX};

/// Le dossier partagé, à la racine du volume.
pub const SHARED_DIR: &[u8] = b"home";
/// Le dossier des dossiers privés, à la racine du volume.
pub const PRIVATE_DIR: &[u8] = b"prive";
/// Fichiers à reprendre par client, au plus.
pub const ADOPT_MAX: usize = 4;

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
    /// Les fichiers de `home` à reprendre dans son dossier privé.
    pub adopt: Vec<&'a [u8]>,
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
    /// Nom ou fichier qui n'est pas un nom du protocole.
    Name,
    /// Espace inconnu.
    Space,
    /// Rang, nom ou fichier répété.
    Duplicate,
    /// Plus de [`GRANTS_MAX`] clients, ou de [`ADOPT_MAX`] fichiers.
    Full,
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
        if table.len() >= GRANTS_MAX {
            return Err(TableError::Full);
        }
        table.push(admission);
    }
    Ok(table)
}

fn parse_entry(entry: &[u8]) -> Result<Admission<'_>, TableError> {
    let mut fields = entry.split(|&b| b == b':');
    let (Some(caller), Some(name), Some(space)) = (fields.next(), fields.next(), fields.next())
    else {
        return Err(TableError::Syntax);
    };
    let files = fields.next();
    if fields.next().is_some() {
        return Err(TableError::Syntax);
    }
    let caller = parse_caller(caller)?;
    if !valid_name(name) {
        return Err(TableError::Name);
    }
    let space = match space {
        b"partage" => Space::Shared,
        b"prive" => Space::Private,
        _ => return Err(TableError::Space),
    };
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
        adopt,
    })
}

/// Un rang : chiffres décimaux, sans zéro de tête, sans le bit
/// [`DERIVED`].
fn parse_caller(text: &[u8]) -> Result<u64, TableError> {
    if text.is_empty() || (text.len() > 1 && text.first() == Some(&b'0')) {
        return Err(TableError::Caller);
    }
    let mut value: u64 = 0;
    for &digit in text {
        if !digit.is_ascii_digit() {
            return Err(TableError::Caller);
        }
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(digit.wrapping_sub(b'0'))))
            .ok_or(TableError::Caller)?;
    }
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
