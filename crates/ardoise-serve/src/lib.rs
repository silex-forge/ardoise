//! Le service de fichiers, sans appel au noyau.
//!
//! [`Server`] sert les demandes du protocole `ardoise-proto` sur un
//! [`Volume`] : un volume Ardoise monté en écriture ([`ArdoiseVolume`]),
//! ou tout autre système de fichiers qui réalise le trait. Le processus du
//! service ne fait que recevoir un message, appeler [`Server::serve`] et
//! répondre.
//!
//! **Chaque client est tenu pour hostile et confiné.** Le noyau donne
//! l'identité de l'appelant (l'étiquette de sa poignée d'appel, qu'il ne
//! peut pas changer) ; le service lui associe un [`Grant`] : un dossier,
//! et le droit d'y écrire ou non. Tout chemin part de ce dossier et ne
//! remonte jamais (aucun `..`, aucun lien) : un client ne nomme rien hors
//! de son sous-arbre. Les poignées sont à lui seul, au plus
//! [`HANDLES_MAX`], et au plus [`CLIENTS_MAX`] clients en tiennent à la
//! fois. Un refus est sans effet.
//!
//! **Dossiers privés** (0.17.0) : la table des clients ([`parse_table`])
//! donne à chaque appelant un nom et un espace ; [`Server::admit`] lui
//! associe le dossier `prive/<nom>`, que nul autre n'atteint. Un client
//! `prive` l'a pour racine ; un client `partage` a `home`, et son dossier
//! privé par une poignée (demande 15, [`Server::serve`]).
//!
//! **Quotas** (0.18.0) : chaque client de la table a un quota d'octets et
//! de fichiers ; [`Server::account`] range chaque dossier privé d'un client
//! `prive` dans son propre compte, à la place gardée, et `home` avec les
//! dossiers privés des clients `partage` dans un compte commun. Au-delà,
//! [`Status::QuotaExceeded`], sans effet.
//!
//! **Clés** (0.19.0) : seul le client des clés de la table (`+cles`) active
//! le chiffrement, déverrouille, change la phrase et tourne la clé
//! maîtresse ; tout autre appelant, et toute poignée dérivée, reçoit
//! [`Status::Denied`]. Sur un volume chiffré, le compte de chaque client
//! `prive` est chiffré. Activer reformate le volume : tous les droits,
//! poignées et dossiers privés sont oubliés, et le processus du service
//! refait l'admission ([`Server::take_reformatted`]). Aucun secret ne
//! s'affiche ni ne se garde ici.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod ardoise;
mod clients;
mod ext4;
mod versions;

use alloc::vec::Vec;

use ardoise_proto::{
    DATA_MAX, HANDLES_MAX, Handle, Hidden, KeyState, Kind, Metadata, NAME_MAX, Old, OpenFlags,
    RECOVERY_LEN, REPLACE_SUFFIX, Reply, Request, Status, TREE_PREFIX, Words, components,
    split_last, valid_name,
};

/// Octets d'un pas de la copie par défaut ([`Volume::copy`]).
const COPY_STEP: usize = 4096;

pub use ardoise::{ArdoiseVolume, REQUEST_BUDGET};
pub use clients::{
    ADOPT_MAX, Admission, Adoption, PRIVATE_DIR, QUOTA_BYTES_MAX, QUOTA_OBJECTS_MAX, Quota,
    SHARED_DIR, Space, TableError, parse_table,
};
pub use ext4::Ext4Volume;

/// Restes de remplacement tus pendant une seule demande de liste, au
/// plus.
pub const SWEEP_MAX: usize = 64;

/// Appelants **sans droit à leur nom** (servis par le droit commun,
/// [`Server::grant_others`]) qui tiennent des poignées en même temps, au
/// plus. Un appelant admis par son nom et une poignée dérivée vivante ont
/// chacun leur session, hors de ce compte (0.21.7, constat A4 de l'audit du
/// 2026-12-24) : personne n'occupe la session d'un autre. Le service tient
/// donc au plus [`GRANTS_MAX`] + [`DERIVED_MAX`] + `CLIENTS_MAX` sessions.
pub const CLIENTS_MAX: usize = 8;
/// Pas de vidage d'arbre faits dans une seule demande, au plus (0.22.0,
/// constat A11 de l'audit du 2026-12-24) : un pas retire un fichier ou un
/// dossier vide, ou descend d'un niveau. Le reste d'un arbre attend la
/// demande suivante.
pub const TREE_STEPS: usize = 64;

/// Niveaux qu'une part de vidage descend au plus sous l'arbre supprimé,
/// la moitié d'une part : plus bas, un sous-dossier est remonté au pied de
/// l'arbre plutôt que descendu, et le reste de la part avance toujours.
const TREE_DEPTH: usize = TREE_STEPS / 2;
/// Arbres en cours de vidage qu'une même origine (un appelant nommé par
/// `init` et tout ce qui descend de lui, ou tous les appelants du droit
/// commun ensemble) fait retenir au service, au plus. Les autres restent
/// sous leur nom tu, et le prochain listage de leur dossier les reprend.
pub const GRAVES_PER_ORIGIN: usize = 4;
/// Arbres en cours de vidage dont le service se souvient, au plus : une
/// part par origine, comme pour les poignées dérivées, pour qu'un client
/// qui supprime beaucoup d'arbres ne prenne pas la place de ceux des
/// autres (relecture de la 0.22.0, m3). Avant, 16 en tout.
pub const GRAVES_MAX: usize = (GRANTS_MAX + 1) * GRAVES_PER_ORIGIN;
/// Noms tus essayés pour un dossier à cacher ou à remonter, quand le
/// premier est pris (relecture de la 0.22.0, M2).
const HIDDEN_NAMES: u8 = 16;
/// Droits donnés à des appelants nommés, au plus.
pub const GRANTS_MAX: usize = 16;
/// Bit des étiquettes des poignées dérivées : le service les choisit,
/// `init` n'en donne jamais qui le portent.
pub const DERIVED: u64 = 1 << 63;
/// Poignées dérivées vivantes d'une même origine (un appelant nommé par
/// `init` et tout ce qui descend de lui), au plus.
pub const DERIVED_PER_ORIGIN: usize = 16;
/// Poignées dérivées vivantes, au plus : **une réserve par appelant
/// nommé**, et une pour tous les appelants servis par le droit commun
/// (0.22.0, constat A9 de l'audit du 2026-12-24). Avant, 64 en tout : quatre
/// applications prenaient tout, et plus personne n'obtenait son dossier
/// privé.
pub const DERIVED_MAX: usize = (GRANTS_MAX + 1) * DERIVED_PER_ORIGIN;

/// Un système de fichiers que le service sait servir. Les objets y sont
/// désignés par un identifiant ; les noms sont ceux du protocole.
pub trait Volume {
    /// Le dossier racine.
    fn root(&self) -> u64;

    /// L'entrée `name` du dossier `dir`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::NotADirectory`]…
    fn lookup(&mut self, dir: u64, name: &[u8]) -> Result<(u64, Kind), Status>;

    /// Métadonnées de l'objet `id`.
    ///
    /// # Errors
    /// [`Status::NotFound`]…
    fn stat(&mut self, id: u64) -> Result<Metadata, Status>;

    /// Lit le fichier `id` à `offset` ; rend le nombre d'octets, moindre
    /// que `buf.len()` à la fin du fichier seulement.
    ///
    /// # Errors
    /// [`Status::NotAFile`]…
    fn read(&mut self, id: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Status>;

    /// L'entrée du dossier `dir` dont le nom suit `after` dans l'ordre des
    /// octets (vide : la première) : son nom dans `name`, sa longueur, son
    /// identifiant.
    ///
    /// # Errors
    /// [`Status::NotADirectory`]…
    fn next(
        &mut self,
        dir: u64,
        after: &[u8],
        name: &mut [u8; NAME_MAX],
    ) -> Result<Option<(usize, u64)>, Status>;

    /// Crée un fichier ou un dossier vide (création exclusive).
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::NoSpace`], [`Status::ReadOnly`]…
    fn create(&mut self, dir: u64, name: &[u8], kind: Kind, now: u64) -> Result<u64, Status>;

    /// Écrit `data` à `offset` dans le fichier `id`, en entier ou pas du
    /// tout.
    ///
    /// # Errors
    /// [`Status::NoSpace`], [`Status::QuotaExceeded`]…
    fn write(&mut self, id: u64, offset: u64, data: &[u8], now: u64) -> Result<(), Status>;

    /// Fixe la taille du fichier `id`.
    ///
    /// # Errors
    /// [`Status::TooLarge`], [`Status::NotAFile`]…
    fn truncate(&mut self, id: u64, size: u64, now: u64) -> Result<(), Status>;

    /// Supprime le fichier ou le dossier vide `name` de `dir`.
    ///
    /// # Errors
    /// [`Status::NotFound`], [`Status::NotEmpty`]…
    fn remove(&mut self, dir: u64, name: &[u8], now: u64) -> Result<(), Status>;

    /// Renomme ou déplace `from` (dossier, nom) vers `to`.
    ///
    /// # Errors
    /// [`Status::Exists`], [`Status::InvalidMove`]…
    fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
        replace: bool,
        now: u64,
    ) -> Result<(), Status>;

    /// Une borne du nombre d'objets du volume, qu'aucun parcours d'un
    /// arbre sain ne dépasse (0.21.7) : un parcours qui la passe suit une
    /// image falsifiée, et s'arrête. Sans borne connue, `u64::MAX`.
    fn objects_bound(&self) -> u64 {
        u64::MAX
    }

    /// Les noms finissant par [`REPLACE_SUFFIX`] sont-ils ici ceux des
    /// remplacements en cours, que le service tait dans les listes et
    /// retire quand plus personne ne les tient ? Non pour le disque d'un
    /// autre (ext4), où un tel nom est un fichier comme un autre.
    fn sweeps_replacements(&self) -> bool {
        false
    }

    /// Écrit dans `buf` la cible du lien symbolique `id` ; rend sa
    /// longueur. Un volume sans liens n'a rien à redéfinir.
    ///
    /// # Errors
    /// [`Status::NotALink`], [`Status::TooLarge`]…
    fn read_link(&mut self, id: u64, buf: &mut [u8]) -> Result<usize, Status> {
        let _ = (id, buf);
        Err(Status::NotALink)
    }

    /// Rend durable tout ce qui précède ; rend la génération du volume.
    ///
    /// # Errors
    /// [`Status::ReadOnly`], [`Status::Io`]…
    fn sync(&mut self) -> Result<u64, Status>;

    /// L'espace vu depuis le dossier `dir` : le volume, et le compte qui
    /// tient `dir` (0.20.0).
    ///
    /// # Errors
    /// [`Status::Unsupported`], ou le refus du volume.
    fn space(&mut self, dir: u64) -> Result<ardoise_proto::Space, Status> {
        let _ = dir;
        Err(Status::Unsupported)
    }

    /// Copie jusqu'à `len` octets du fichier `from` (à `from_offset`) dans
    /// le fichier `to` (à `to_offset`) ; rend les octets copiés. Moins que
    /// `len` : la source est finie, ou une écriture a été refusée après
    /// d'autres (le refus revient au prochain appel, sans effet). Rien de
    /// copié et un refus : le refus. Par défaut, par pas de 4 Kio, chacun
    /// écrit en entier ou pas du tout.
    ///
    /// # Errors
    /// Le refus de la première lecture ou écriture.
    fn copy(
        &mut self,
        from: (u64, u64),
        to: (u64, u64),
        len: u32,
        now: u64,
    ) -> Result<u32, Status> {
        let mut buf = [0u8; COPY_STEP];
        let mut done = 0u32;
        while done < len {
            let want = usize::try_from(len.saturating_sub(done))
                .map_or(COPY_STEP, |left| left.min(COPY_STEP));
            let chunk = buf.get_mut(..want).ok_or(Status::BadRequest)?;
            let at = |offset: u64| offset.checked_add(u64::from(done)).ok_or(Status::TooLarge);
            let step = self.read(from.0, at(from.1)?, chunk).and_then(|n| {
                let read = chunk.get(..n).ok_or(Status::Io)?;
                if n > 0 {
                    self.write(to.0, at(to.1)?, read, now)?;
                }
                Ok(n)
            });
            let n = match step {
                Ok(n) => n,
                Err(status) if done == 0 => return Err(status),
                Err(_) => break,
            };
            done = done.saturating_add(u32::try_from(n).map_err(|_| Status::Io)?);
            if n < want {
                break;
            }
        }
        Ok(done)
    }

    /// Range les dossiers `dirs` (non vides) et tout ce qu'ils contiennent
    /// dans un même compte, borné par `quota` ; avec `guard`, la place du
    /// compte est gardée contre les autres. Le compte est celui du premier
    /// dossier s'il en a un qui n'est pas dans `taken` (ceux d'autres
    /// clients), sinon un neuf. À valider ([`Volume::sync`]) ; à refaire à
    /// chaque montage (la place gardée n'est pas écrite). Un volume sans
    /// comptes n'a rien à redéfinir.
    ///
    /// # Errors
    /// [`Status::Unsupported`], ou le refus du volume.
    fn account(
        &mut self,
        owner: &[u8],
        dirs: &[(u64, &[u8])],
        quota: Quota,
        guard: bool,
        taken: &[u32],
        now: u64,
    ) -> Result<Account, Status> {
        let _ = (owner, dirs, quota, guard, taken, now);
        Err(Status::Unsupported)
    }

    /// `dir` peut-il entrer dans le compte dont `first` est le premier
    /// dossier ? Faux pour le dossier plein et scellé d'un autre compte
    /// (un client passé d'un espace à l'autre) : ce client seul est écarté,
    /// pas le compte entier (relecture de la 0.21.8, n2).
    fn enters(&mut self, first: u64, dir: u64, taken: &[u32]) -> bool {
        let _ = (first, dir, taken);
        true
    }

    /// L'état du chiffrement ; un volume qui ne chiffre pas est en clair.
    ///
    /// # Errors
    /// Le refus du volume.
    fn key_state(&mut self) -> Result<KeyState, Status> {
        Ok(KeyState::Clear)
    }

    /// Les comptes de ce volume sont-ils liés à leur client (0.21.8) ?
    /// Faux pour un volume chiffré activé avant : le service le dit au
    /// journal.
    ///
    /// # Errors
    /// Le refus du volume.
    fn accounts_bound(&mut self) -> Result<bool, Status> {
        Ok(true)
    }

    /// Peut-on y faire un dossier sans qu'il soit en clair sur un volume
    /// chiffré (0.21.4) ? Un volume qui ne chiffre pas : toujours.
    ///
    /// # Errors
    /// [`Status::Locked`] (pas de clé), [`Status::NoEntropy`] (pas d'aléa).
    fn can_seal(&mut self) -> Result<(), Status> {
        Ok(())
    }

    /// Reformate en volume neuf et chiffré sous `phrase` ; rend la clé de
    /// secours.
    ///
    /// # Errors
    /// [`Status::Unsupported`], ou le refus du volume.
    fn activate(&mut self, phrase: &[u8], now: u64) -> Result<[u8; RECOVERY_LEN], Status> {
        let _ = (phrase, now);
        Err(Status::Unsupported)
    }

    /// Déverrouille par la phrase, ou par la clé de secours si `recovery`.
    ///
    /// # Errors
    /// [`Status::Unsupported`], [`Status::BadSecret`]…
    fn unlock(&mut self, recovery: bool, secret: &[u8]) -> Result<(), Status> {
        let _ = (recovery, secret);
        Err(Status::Unsupported)
    }

    /// Change la phrase ; rend ce qu'il reste de l'ancienne sur le
    /// périphérique (0.22.0).
    ///
    /// # Errors
    /// [`Status::Unsupported`], [`Status::BadSecret`], [`Status::Io`]
    /// (rien n'a changé), [`Status::Unsettled`]…
    fn change_passphrase(&mut self, current: &[u8], new: &[u8]) -> Result<Old, Status> {
        let _ = (current, new);
        Err(Status::Unsupported)
    }

    /// Tourne la clé maîtresse ; rend la clé de secours neuve et ce qu'il
    /// reste de l'ancien secret sur le périphérique (0.22.0) ; issue
    /// incertaine : la clé quand même, avec [`Old::Unsettled`].
    ///
    /// # Errors
    /// [`Status::Unsupported`], [`Status::BadSecret`], [`Status::Io`]
    /// (rien n'a changé)…
    fn rotate(&mut self, current: &[u8], new: &[u8]) -> Result<([u8; RECOVERY_LEN], Old), Status> {
        let _ = (current, new);
        Err(Status::Unsupported)
    }

    /// Le volume refuse-t-il toute écriture depuis un refus du
    /// périphérique (0.22.0) ? Lu après une opération de clés, pour le
    /// journal.
    fn read_only(&self) -> bool {
        false
    }

    /// Reverrouille.
    ///
    /// # Errors
    /// [`Status::Unsupported`], [`Status::NotEmpty`]…
    fn lock(&mut self) -> Result<(), Status> {
        Err(Status::Unsupported)
    }

    /// Abandonne ce qui attend d'être validé : retour à la dernière
    /// génération validée (0.21.4, après une réadmission dont la
    /// validation a échoué). Un volume sans modifications en attente n'a
    /// rien à faire.
    ///
    /// # Errors
    /// [`Status::Io`]… : la génération validée n'a pas pu être relue.
    fn forget_pending(&mut self) -> Result<(), Status> {
        Ok(())
    }
}

/// Un compte du volume, tel que l'a laissé [`Volume::account`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Account {
    /// Son numéro sur le volume.
    pub id: u32,
    /// Octets qu'il tient (blocs de 4 Kio comptés, métadonnées comprises).
    pub bytes: u64,
    /// Fichiers et dossiers qu'il tient.
    pub objects: u64,
    /// Il tient déjà plus que son quota (un volume d'avant, ou un quota
    /// baissé) : rien de plus n'y entre, ce qui y est reste.
    pub over: bool,
}

/// Ce que [`Server::account`] a fait d'un compte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accounted<'a> {
    /// Le nom du client, ou [`SHARED_DIR`] pour le compte commun des
    /// clients `partage`.
    pub name: &'a [u8],
    /// Son quota (pour `home`, la somme de ceux des clients `partage`).
    pub quota: Quota,
    /// Sa place est-elle gardée (un client `prive`) ?
    pub guarded: bool,
    /// Le compte, ou le refus du volume.
    pub result: Result<Account, Status>,
    /// Refusé, et un dossier **vide** de ce compte a été retiré du
    /// volume (il sera refait, neuf, à la prochaine admission). C'est ce
    /// que laisse voir un compte vidé hors ligne : à dire au journal.
    pub withdrawn: bool,
}

/// Ce qu'un client peut atteindre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    /// Le dossier dont part chacun de ses chemins.
    pub root: u64,
    /// Peut-il créer, écrire, renommer, supprimer ?
    pub write: bool,
}

/// Refus d'un droit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantError {
    /// Le chemin ne désigne pas un dossier du volume.
    Root(Status),
    /// Déjà [`GRANTS_MAX`] appelants nommés.
    Full,
    /// Ce dossier privé est déjà celui d'un autre appelant.
    Taken,
}

/// Pourquoi une réadmission a échoué ([`Server::readmitted`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadmitError {
    /// Un compte n'a pas pu être vérifié : ses clients sont sans droit,
    /// les autres servis.
    Accounts(Status),
    /// Rien n'a pu être validé : aucun client n'a de droit sur des données.
    Fatal(Status),
}

/// Ce que le service écrit à son journal après une opération de clés
/// (changement de phrase, rotation) qui ne s'est pas faite en entier
/// (0.22.0). Le client reçoit la même chose dans sa réponse ; aucun secret
/// n'est dans ces lignes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyNotice {
    /// Faite, et elle tient ; l'ancien secret n'est pas confirmé effacé.
    OldSecretLeft,
    /// Le périphérique n'a pas confirmé : l'ancien secret ou le nouveau
    /// ouvrira au démarrage suivant.
    Unsettled,
    /// Non faite : le périphérique a refusé avant que rien ne change.
    NotDone,
    /// Faite, l'ancien secret effacé, mais le périphérique a refusé une
    /// écriture en route : le service n'écrit plus jusqu'au redémarrage.
    ReadOnly,
}

impl KeyNotice {
    /// La ligne du journal, sans le nom du service ni fin de ligne.
    #[must_use]
    pub const fn line(self) -> &'static [u8] {
        match self {
            Self::OldSecretLeft => {
                b"key change done, old secret not erased from the disk, retried at next start"
            }
            Self::Unsettled => {
                b"key change unsettled, the disk did not confirm: old or new secret at next start"
            }
            Self::NotDone => b"key change not done, the disk refused: the old secret still opens",
            Self::ReadOnly => {
                b"key change done, but the disk refused a write: read-only until the next start"
            }
        }
    }
}

/// Pourquoi l'admission est à refaire ([`Server::take_readmission`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readmission {
    /// Le volume a été reformaté (activation) : droits et poignées oubliés.
    Reformatted,
    /// Le volume a été déverrouillé : rien n'est oublié.
    Unlocked,
}

/// L'époque d'un processus du service, pour [`Server::allow_derive`], ou
/// `None` : personne ne dérivera. `revoked` : le noyau a coupé toutes les
/// poignées dérivées d'avant ; `clock` : son horloge monotone, en
/// nanosecondes ; `random` : un mot d'aléa du processeur.
///
/// - Sans la révocation, rien : une vieille poignée vivrait encore.
/// - L'horloge d'abord, que deux processus successifs ne lisent jamais
///   égale — sauf nulle (un noyau sans fréquence d'horloge rend zéro à
///   chacun, relecture de la 0.21.7, m1) : elle ne compte alors pas.
/// - À défaut l'aléa, non nul (deux époques ne se suivent plus, elles ne
///   se rencontrent qu'avec une chance sur 2⁶² par étiquette).
#[must_use]
pub fn derive_epoch(revoked: bool, clock: Option<u64>, random: Option<u64>) -> Option<u64> {
    let known = |n: &u64| *n & ((DERIVED - 1) >> 1) != 0;
    if !revoked {
        return None;
    }
    clock.filter(known).or_else(|| random.filter(known))
}

/// Un arbre supprimé, renommé sous son nom tu, pas encore vidé.
#[derive(Clone)]
struct Grave {
    dir: u64,
    /// Son nom tu dans `dir`, tel que trouvé (un reste d'avant une coupure
    /// garde le sien).
    name: Vec<u8>,
    id: u64,
    /// Pas faits : au-delà de quatre par objet possible du volume, ce
    /// n'est pas un arbre (constat A3), il est laissé sous son nom tu.
    spent: u64,
    /// L'origine qui l'a fait retenir : l'appelant nommé dont descend la
    /// demande, ou `None` pour le droit commun.
    owner: Option<u64>,
}

/// Le nom n'est pas montré : sur un volume étranger, ou pour un reste
/// d'avant, c'est un nom qu'un client a pu choisir (relecture de la
/// 0.22.0, m4).
impl core::fmt::Debug for Grave {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Grave")
            .field("dir", &self.dir)
            .field("id", &self.id)
            .field("spent", &self.spent)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

/// Une poignée dérivée vivante.
#[derive(Clone, Copy, Debug)]
struct Derived {
    /// Son étiquette ([`DERIVED`] et un numéro jamais redonné, ni par ce
    /// processus du service ni par un suivant : [`Server::allow_derive`]).
    tag: u64,
    /// L'étiquette d'où elle a été dérivée.
    parent: u64,
    /// L'appelant nommé au bout de la chaîne.
    origin: u64,
    grant: Grant,
    /// Donnée par `Private` : redemandée, elle est remplacée.
    private: bool,
}

/// Un objet ouvert par un client.
#[derive(Clone, Copy, Debug)]
struct Open {
    /// Numéro de l'ouverture : une poignée fermée ne redevient pas valide
    /// quand sa case resservira.
    serial: u32,
    id: u64,
    kind: Kind,
    write: bool,
    /// Le dossier où l'objet a été ouvert (0 pour la racine de
    /// l'appelant) : celui dont le numéro de version change quand il est
    /// écrit.
    dir: u64,
}

/// Les poignées d'un client. N'existe que tant qu'il en tient.
#[derive(Debug)]
struct Session {
    caller: u64,
    open: [Option<Open>; HANDLES_MAX],
}

/// Le service de fichiers d'un volume.
#[derive(Debug)]
pub struct Server<V> {
    volume: V,
    grants: Vec<(u64, Grant)>,
    /// Le dossier privé de chaque appelant admis.
    private: Vec<(u64, u64)>,
    others: Option<Grant>,
    sessions: Vec<Session>,
    serial: u32,
    /// Le service sait-il faire donner une poignée par le noyau ?
    deriving: bool,
    derived: Vec<Derived>,
    /// Dernier numéro de poignée dérivée donné ; part de l'époque du
    /// processus ([`Server::allow_derive`]).
    last_derived: u64,
    /// Étiquette à faire donner avec la réponse qui vient d'être rendue.
    given: Option<u64>,
    /// Ce que la dernière opération de clés laisse à dire au journal.
    notice: Option<KeyNotice>,
    /// Étiquettes à révoquer partout.
    revoked: Vec<u64>,
    /// Arbres supprimés qui restent à vider (constat A11) : le dossier qui
    /// tient le nom tu, l'objet, et les pas déjà faits.
    graves: Vec<Grave>,
    /// Le client des clés (`+cles`), s'il y en a un.
    keys: Option<u64>,
    /// Le volume vient d'être reformaté : l'admission est à refaire.
    reformatted: bool,
    /// Le volume vient d'être déverrouillé : l'admission est à refaire
    /// pour poser ce qu'elle n'a pas pu poser verrouillée (0.21.3).
    unlocked: bool,
    /// [`Server::give_up`] déjà fait pour la réadmission en cours.
    given_up: bool,
    /// Clients admis dont les dossiers ne sont pas encore vérifiés dans
    /// leur compte (0.21.4) : aucun droit sur des données, seulement les
    /// demandes de clés pour le client des clés.
    unverified: Vec<u64>,
    /// Numéros de version des dossiers (0.21.0).
    versions: versions::Versions,
}

/// Numéros d'ouverture : 24 bits, jamais 0.
const SERIAL_MASK: u32 = 0x00FF_FFFF;

impl<V: Volume> Server<V> {
    /// Service de `volume`, sans aucun client : tout appelant est refusé
    /// tant qu'un droit ne lui est pas donné.
    pub const fn new(volume: V) -> Self {
        Self {
            volume,
            grants: Vec::new(),
            private: Vec::new(),
            others: None,
            sessions: Vec::new(),
            serial: 0,
            deriving: false,
            derived: Vec::new(),
            last_derived: 0,
            given: None,
            notice: None,
            revoked: Vec::new(),
            graves: Vec::new(),
            keys: None,
            reformatted: false,
            unlocked: false,
            given_up: false,
            unverified: Vec::new(),
            versions: versions::Versions::new(),
        }
    }

    /// Le volume a-t-il été reformaté (activation du chiffrement) depuis
    /// le dernier appel ? Alors droits, poignées et dossiers privés sont
    /// oubliés (les poignées dérivées sont à révoquer) : au processus du
    /// service de refaire l'admission avant de servir à nouveau.
    pub const fn take_reformatted(&mut self) -> bool {
        core::mem::replace(&mut self.reformatted, false)
    }

    /// L'admission est-elle à refaire depuis le dernier appel : volume
    /// reformaté ([`Server::take_reformatted`]) ou **déverrouillé**
    /// (0.21.3) ? Déverrouillé, rien n'est oublié : la réadmission pose ce
    /// qu'une admission verrouillée n'a pas pu poser (`home` d'un volume
    /// coupé avant de l'avoir, comptes chiffrés et leurs quotas).
    pub const fn take_readmission(&mut self) -> Option<Readmission> {
        let reformatted = core::mem::replace(&mut self.reformatted, false);
        let unlocked = core::mem::replace(&mut self.unlocked, false);
        self.given_up = false;
        if reformatted {
            Some(Readmission::Reformatted)
        } else if unlocked {
            Some(Readmission::Unlocked)
        } else {
            None
        }
    }

    /// Refait l'admission que la dernière demande appelle (activation,
    /// déverrouillage) **avant** que sa réponse `reply` parte, et rend la
    /// réponse à donner (0.21.4 ; avant, le succès partait d'abord). Un
    /// déverrouillage dont la réadmission échoue est répondu par cet
    /// échec : le volume reste ouvert (la phrase était juste, les clients
    /// vérifiés lisent et écrivent), les autres restent sans droit sur des
    /// données, et l'état des clés le dit. Une activation garde sa
    /// réponse, la clé de secours, seule à rouvrir le volume avec la
    /// phrase ; ses clients non vérifiés restent sans droit.
    ///
    /// Un échec [`ReadmitError::Fatal`] (rien de validé) retire tout droit
    /// sur des données à tous les clients et reverrouille le volume :
    /// l'état des clés le dit (`Locked`), et le client des clés peut
    /// déverrouiller de nouveau, ce qui refait l'admission (relecture de
    /// la 0.21.4, m3).
    pub fn readmitted(
        &mut self,
        reply: Words,
        readmit: impl FnOnce(&mut Self, Readmission) -> Result<(), ReadmitError>,
    ) -> Words {
        let Some(why) = self.take_readmission() else {
            return reply;
        };
        match readmit(self, why) {
            Ok(()) => reply,
            Err(ReadmitError::Accounts(status)) if why == Readmission::Unlocked => {
                [status.code(), 0, 0, 0]
            }
            Err(ReadmitError::Accounts(_)) => reply,
            Err(ReadmitError::Fatal(status)) => {
                // Déjà fait (et dit au journal) par `readmit` le plus
                // souvent ; sinon ici. Réussi ou non, `key_state` dit l'état
                // réel, et aucun client n'a plus de droit.
                if !self.given_up {
                    let _ = self.give_up();
                }
                match why {
                    Readmission::Unlocked => [status.code(), 0, 0, 0],
                    // La clé de secours est rendue quand même : sans elle,
                    // seule la phrase rouvre le volume.
                    Readmission::Reformatted => reply,
                }
            }
        }
    }

    /// Après une réadmission qui n'a rien pu valider : aucun client n'a
    /// plus de droit sur des données, la table des dossiers vérifiés est
    /// vidée (ses identifiants d'objets, abandonnés, seraient réattribués :
    /// relecture du correctif, point 2), ce qui attend est abandonné, puis
    /// le volume est reverrouillé. Un abandon impossible ne reverrouille
    /// pas (verrouiller validerait ce qui devait être abandonné) : le volume
    /// reste déverrouillé, sans aucun droit, et l'erreur est rendue pour le
    /// journal.
    ///
    /// # Errors
    /// L'échec de l'abandon ou du verrouillage.
    pub fn give_up(&mut self) -> Result<(), Status> {
        self.given_up = true;
        let callers: Vec<u64> = self
            .grants
            .iter()
            .map(|(c, _)| *c)
            .chain(self.private.iter().map(|(c, _)| *c))
            .collect();
        for caller in callers {
            self.disown(caller);
        }
        self.grants.clear();
        self.private.clear();
        self.volume.forget_pending()?;
        self.volume.lock()
    }

    /// Oublie tout ce qui désignait l'ancien volume ; le client des clés
    /// le reste.
    fn reset(&mut self) {
        self.grants.clear();
        self.private.clear();
        self.unverified.clear();
        self.others = None;
        self.sessions.clear();
        let tags: Vec<u64> = self.derived.iter().map(|d| d.tag).collect();
        self.derived.clear();
        self.graves.clear();
        self.revoked.extend(tags);
        self.reformatted = true;
    }

    /// Les demandes de clés, réservées au client des clés.
    fn keys<'b>(
        &mut self,
        caller: u64,
        request: &Request<'_>,
        now: u64,
        scratch: &'b mut [u8; DATA_MAX],
    ) -> Result<Reply<'b>, Status> {
        if caller & DERIVED != 0 || self.keys != Some(caller) {
            return Err(Status::Denied);
        }
        // Verrouiller, déverrouiller ou reformater change ce que chaque
        // dossier montre : tous les numéros de version changent.
        if !matches!(request, Request::KeyState) {
            self.versions.touch_all(now);
        }
        // La clé par référence, effacée à sa place : passée par valeur
        // (le tableau est `Copy`), seule la copie l'aurait été.
        let recovery = |scratch: &'b mut [u8; DATA_MAX], key: &mut [u8; RECOVERY_LEN]| {
            let mut out = scratch.get_mut(..RECOVERY_LEN).ok_or(Status::Io);
            if let Ok(out) = &mut out {
                out.copy_from_slice(key);
            }
            ardoise_proto::wipe(key);
            Ok(Hidden(&*out?))
        };
        match *request {
            Request::KeyState => {
                let out = scratch.get_mut(..1).ok_or(Status::Io)?;
                out.fill(self.volume.key_state()?.code());
                Ok(Reply::Data(out))
            }
            Request::Activate { phrase } => {
                // Déjà chiffré : refusé sans rien oublier.
                if self.volume.key_state()? != KeyState::Clear {
                    return Err(Status::Exists);
                }
                let mut key = self.volume.activate(phrase.0, now);
                // Reformaté, ou coupé en route (le volume reste alors en
                // lecture seule) : plus rien de l'ancien volume ne se sert
                // sans refaire l'admission.
                if key.is_ok() || self.volume.key_state() != Ok(KeyState::Clear) {
                    self.reset();
                }
                let key = key.as_mut().map_err(|e| *e)?;
                // `home` n'est plus fait ici, en clair puis rendu durable
                // avant les comptes (relecture de 0.21.3, constat 2) : la
                // réadmission, que la boucle fait avant de rendre cette
                // réponse, le fait chiffré, comptes compris, en une seule
                // validation.
                recovery(scratch, key).map(Reply::Secret)
            }
            Request::Unlock { recovery, secret } => {
                self.volume.unlock(recovery, secret.0)?;
                self.unlocked = true;
                Ok(Reply::Done)
            }
            Request::ChangePassphrase { current, new } => {
                let done = self.volume.change_passphrase(current.0, new.0);
                self.note(done);
                Ok(Reply::Rekeyed(done?))
            }
            Request::Rotate { current, new } => {
                let mut done = self.volume.rotate(current.0, new.0);
                self.note(done.as_ref().map(|(_, old)| *old).map_err(|e| *e));
                let (key, old) = done.as_mut().map_err(|e| *e)?;
                let old = *old;
                recovery(scratch, key).map(|key| Reply::NewKey { key, old })
            }
            Request::Lock => {
                self.volume.lock()?;
                Ok(Reply::Done)
            }
            _ => Err(Status::BadRequest),
        }
    }

    /// Retient ce que le service doit écrire à son journal de l'issue
    /// d'une opération de clés (relecture de la 0.22.0, M1) : rien pour
    /// une réussite entière ni pour un refus ordinaire (mauvais secret,
    /// place), que le client apprend seul.
    fn note(&mut self, outcome: Result<Old, Status>) {
        self.notice = match outcome {
            Ok(Old::Left) => Some(KeyNotice::OldSecretLeft),
            Ok(Old::Unsettled) | Err(Status::Unsettled) => Some(KeyNotice::Unsettled),
            Err(Status::Io | Status::Corrupted) => Some(KeyNotice::NotDone),
            Ok(Old::Erased) if self.volume.read_only() => Some(KeyNotice::ReadOnly),
            Ok(Old::Erased) | Err(_) => return,
        };
    }

    /// Ce que la dernière opération de clés laisse à écrire au journal du
    /// service, une fois (0.22.0) ; `None` : rien. La boucle du service
    /// le demande après chaque réponse.
    pub const fn take_key_notice(&mut self) -> Option<KeyNotice> {
        self.notice.take()
    }

    /// Le service sait faire donner par le noyau une poignée étiquetée et
    /// en révoquer par étiquette : les clients peuvent dériver. Sans
    /// cela, une dérivation est refusée ([`Status::Unsupported`]).
    ///
    /// `epoch` est l'époque de ce processus du service : les numéros des
    /// étiquettes dérivées la suivent (ses 62 bits bas). Elle doit être
    /// plus grande que tout numéro donné par un processus d'avant sur le
    /// même point de réception — l'horloge monotone du démarrage, en
    /// nanosecondes, le garantit (une dérivation prend plus d'une
    /// nanoseconde) — car le noyau garde les poignées des clients quand le
    /// service est relancé : une étiquette redonnée ouvrirait à l'ancien
    /// détenteur le dossier du nouveau (constat A2 de l'audit du
    /// 2026-12-24). Le processus du service coupe en plus, avant de
    /// servir, toutes les poignées dérivées d'avant (`ardoise_boucle`).
    ///
    /// Rappelée, elle ne fait jamais reculer les numéros.
    pub fn allow_derive(&mut self, epoch: u64) {
        self.deriving = true;
        self.last_derived = self.last_derived.max(epoch & ((DERIVED - 1) >> 1));
    }

    /// L'étiquette de la poignée à joindre à la réponse que [`Server::serve`]
    /// vient de rendre (une dérivation acceptée) : au service de la
    /// fabriquer (`SEND`, étiquetée ainsi) et de la donner avec la
    /// réponse ; s'il n'y parvient pas, [`Server::forget`].
    pub const fn take_given(&mut self) -> Option<u64> {
        self.given.take()
    }

    /// Une étiquette dont toutes les poignées sont à révoquer (une poignée
    /// à laquelle on a renoncé, ou qui en descend), jusqu'à `None`.
    pub fn take_revoked(&mut self) -> Option<u64> {
        self.revoked.pop()
    }

    /// Le noyau a refusé de révoquer `tag` : l'étiquette sera rendue de
    /// nouveau par [`Server::take_revoked`] (0.21.7). Au plus
    /// [`DERIVED_MAX`] étiquettes attendent ainsi ; au-delà, la plus
    /// ancienne est abandonnée. Aucune ne donne de droit : sortie de la
    /// table du service, jamais redonnée, coupée à la relance suivante.
    pub fn revoke_again(&mut self, tag: u64) {
        if !self.revoked.contains(&tag) {
            if self.revoked.len() >= DERIVED_MAX {
                self.revoked.remove(0);
            }
            self.revoked.push(tag);
        }
    }

    /// Oublie la poignée dérivée `tag` (le noyau n'a pas pu la donner) et
    /// ce qui en descend ; leurs étiquettes sont à révoquer.
    pub fn forget(&mut self, tag: u64) {
        let mut gone = Vec::new();
        gone.push(tag);
        // Une passe par génération : au plus DERIVED_MAX passes.
        let mut grew = true;
        while grew {
            grew = false;
            for derived in &self.derived {
                if gone.contains(&derived.parent) && !gone.contains(&derived.tag) {
                    gone.push(derived.tag);
                    grew = true;
                }
            }
        }
        self.derived.retain(|derived| !gone.contains(&derived.tag));
        self.sessions
            .retain(|session| !gone.contains(&session.caller));
        self.revoked.extend(gone);
    }

    /// Dérive pour `caller`, qui tient `grant`, le dossier `path` de son
    /// sous-arbre.
    fn derive(
        &mut self,
        caller: u64,
        grant: Grant,
        path: &[u8],
        write: bool,
    ) -> Result<(), Status> {
        if !self.deriving {
            return Err(Status::Unsupported);
        }
        if write && !grant.write {
            return Err(Status::Denied);
        }
        let root = match walk(&mut self.volume, grant.root, path)? {
            (root, Kind::Directory) => root,
            _ => return Err(Status::NotADirectory),
        };
        self.mint(caller, Grant { root, write }, false)
    }

    /// Une poignée dérivée neuve pour `caller`, qui atteint `grant` :
    /// enregistrée, son étiquette à faire donner avec la réponse.
    fn mint(&mut self, caller: u64, grant: Grant, private: bool) -> Result<(), Status> {
        let origin = self
            .derived
            .iter()
            .find(|derived| derived.tag == caller)
            .map_or(caller, |derived| derived.origin);
        // Chaque appelant nommé a sa réserve ; ceux du droit commun, qui
        // n'ont pas de nom, en partagent une (constat A9).
        let own = self.grants.iter().any(|(c, _)| *c == origin);
        let lineage = self
            .derived
            .iter()
            .filter(|d| {
                if own {
                    d.origin == origin
                } else {
                    !self.grants.iter().any(|(c, _)| *c == d.origin)
                }
            })
            .count();
        if self.derived.len() >= DERIVED_MAX || lineage >= DERIVED_PER_ORIGIN {
            return Err(Status::Limit);
        }
        let number = self
            .last_derived
            .checked_add(1)
            .filter(|&n| n & DERIVED == 0);
        let number = number.ok_or(Status::Limit)?;
        self.last_derived = number;
        let tag = DERIVED | number;
        self.derived.push(Derived {
            tag,
            parent: caller,
            origin,
            grant,
            private,
        });
        self.given = Some(tag);
        Ok(())
    }

    /// Le dossier privé de l'appelant `caller` : une poignée sur lui,
    /// jamais pour une poignée dérivée (même de celui qui en a un).
    fn private(&mut self, caller: u64, write: bool) -> Result<(), Status> {
        if caller & DERIVED != 0 {
            return Err(Status::Denied);
        }
        let root = self
            .private
            .iter()
            .find(|(c, _)| *c == caller)
            .map(|(_, root)| *root)
            .ok_or(Status::Denied)?;
        if self.unverified.contains(&caller) {
            return Err(Status::Denied);
        }
        if !self.deriving {
            return Err(Status::Unsupported);
        }
        // Le dossier peut avoir été supprimé par son propriétaire.
        self.volume.stat(root)?;
        // Redemandée, la poignée privée **remplace** la précédente, qui
        // est révoquée avec ce qui en descend (constat A9) : un client qui
        // la redemande à chaque démarrage sans y renoncer n'épuise plus sa
        // réserve.
        let before: Vec<u64> = self
            .derived
            .iter()
            .filter(|d| d.private && d.parent == caller)
            .map(|d| d.tag)
            .collect();
        for tag in before {
            self.forget(tag);
        }
        self.mint(caller, Grant { root, write }, true)
    }

    /// Admet le client `admission` de la table : son dossier privé,
    /// `prive/<nom>`, est fait s'il manque (à valider par
    /// [`Server::commit`]) ; il reçoit `home` (espace partagé) ou ce
    /// dossier (espace privé) comme racine, en écriture. Réadmettre le
    /// même client ne change rien. Les fichiers à reprendre ne sont pas
    /// touchés ici ([`Server::adopt`]).
    ///
    /// `home` est fait s'il manque (0.21.3 : un volume coupé entre sa
    /// construction et la fin de l'activation n'en a pas). Sur un volume
    /// chiffré sans clé ou sans aléa ([`Volume::can_seal`]), aucun dossier
    /// manquant n'est fait, il le serait en clair (0.21.4) : le client est
    /// admis sans aucun droit (le client des clés garde ses demandes de
    /// clés), et la réadmission qui suit le déverrouillage
    /// ([`Server::readmitted`]) le fait.
    ///
    /// Admis, un client n'a de droit sur des données qu'une fois ses
    /// dossiers vérifiés dans leur compte par [`Server::account`] (0.21.4).
    ///
    /// # Errors
    /// [`GrantError::Root`] si `prive`, `prive/<nom>` ou `home` n'est pas
    /// un dossier (ou ne peut pas être fait), [`GrantError::Taken`] si ce
    /// dossier est déjà celui d'un autre appelant, [`GrantError::Full`].
    pub fn admit(&mut self, admission: &Admission<'_>, now: u64) -> Result<(), GrantError> {
        let root = self.volume.root();
        let dir = match self
            .directory(root, PRIVATE_DIR, now)
            .and_then(|parent| self.directory(parent, admission.name, now))
        {
            Ok(dir) => dir,
            // Volume chiffré, sans clé ou sans aléa : son dossier n'est pas
            // fait (il le serait en clair) ; admis sans aucun droit, son
            // compte dira pourquoi, et la réadmission le fera (0.21.4).
            Err(Status::Locked | Status::NoEntropy) => {
                self.grants.retain(|(c, _)| *c != admission.caller);
                self.private.retain(|(c, _)| *c != admission.caller);
                if !self.unverified.contains(&admission.caller) {
                    self.unverified.push(admission.caller);
                }
                if admission.keys {
                    self.keys = Some(admission.caller);
                }
                return Ok(());
            }
            Err(status) => return Err(GrantError::Root(status)),
        };
        if self
            .private
            .iter()
            .any(|&(caller, id)| id == dir && caller != admission.caller)
        {
            return Err(GrantError::Taken);
        }
        let grant = match admission.space {
            Space::Shared => self.shared_grant(root, now)?,
            Space::Private => Some(Grant {
                root: dir,
                write: true,
            }),
        };
        match grant {
            Some(grant) => {
                if let Some(slot) = self.grants.iter_mut().find(|(c, _)| *c == admission.caller) {
                    slot.1 = grant;
                } else if self.grants.len() < GRANTS_MAX {
                    self.grants.push((admission.caller, grant));
                } else {
                    return Err(GrantError::Full);
                }
            }
            None => self.grants.retain(|(c, _)| *c != admission.caller),
        }
        // Aucun droit sur des données avant que `account` ait vérifié ses
        // dossiers dans son compte (relecture de 0.21.3, constats 1 et 2) ;
        // réadmis au même dossier déjà vérifié, rien ne change.
        let same = self.private.contains(&(admission.caller, dir));
        self.private
            .retain(|(caller, _)| *caller != admission.caller);
        self.private.push((admission.caller, dir));
        if !same && !self.unverified.contains(&admission.caller) {
            self.unverified.push(admission.caller);
        }
        if admission.keys {
            self.keys = Some(admission.caller);
        }
        Ok(())
    }

    /// `home` en écriture, fait s'il manque ; rien sur un volume
    /// verrouillé qui ne l'a pas encore.
    fn shared_grant(&mut self, root: u64, now: u64) -> Result<Option<Grant>, GrantError> {
        match self.root_grant(SHARED_DIR, true) {
            Err(GrantError::Root(Status::NotFound)) => {
                match self.directory(root, SHARED_DIR, now) {
                    // Pas de quoi le faire chiffré : pas de `home`, pas de droit.
                    Err(Status::Locked | Status::NoEntropy) => Ok(None),
                    Err(status) => Err(GrantError::Root(status)),
                    Ok(home) => Ok(Some(Grant {
                        root: home,
                        write: true,
                    })),
                }
            }
            grant => grant.map(Some),
        }
    }

    /// Le dossier `name` de `parent`, fait s'il manque.
    fn directory(&mut self, parent: u64, name: &[u8], now: u64) -> Result<u64, Status> {
        if !valid_name(name) {
            return Err(Status::InvalidName);
        }
        match self.volume.lookup(parent, name) {
            Ok((id, Kind::Directory)) => Ok(id),
            Ok(_) => Err(Status::NotADirectory),
            // Sur un volume chiffré, rien ne se fait qui ne puisse être
            // chiffré aussitôt par son compte (0.21.4).
            Err(Status::NotFound) => {
                self.volume.can_seal()?;
                self.volume.create(parent, name, Kind::Directory, now)
            }
            Err(status) => Err(status),
        }
    }

    /// Reprend le fichier `name` du dossier partagé `home` dans le dossier
    /// privé de `caller` (admis) : un renommage, tout ou rien, qui ne
    /// remplace jamais. Sert à sortir de `home` ce qu'un service y rangeait
    /// avant d'avoir un dossier privé. À valider par [`Server::commit`].
    ///
    /// # Errors
    /// [`Status::Denied`] (pas de dossier privé), [`Status::InvalidName`],
    /// [`Status::NotAFile`] (ce n'est pas un fichier), ou le refus du
    /// volume ; un refus est sans effet.
    pub fn adopt(&mut self, caller: u64, name: &[u8], now: u64) -> Result<Adoption, Status> {
        let dir = self
            .private
            .iter()
            .find(|(c, _)| *c == caller)
            .map(|(_, dir)| *dir)
            .ok_or(Status::Denied)?;
        if !valid_name(name) {
            return Err(Status::InvalidName);
        }
        let root = self.volume.root();
        let home = match self.volume.lookup(root, SHARED_DIR) {
            Ok((home, Kind::Directory)) => home,
            Ok(_) => return Err(Status::NotADirectory),
            Err(Status::NotFound) => return Ok(Adoption::Absent),
            Err(status) => return Err(status),
        };
        match self.volume.lookup(home, name) {
            Ok((_, Kind::File)) => {}
            Ok(_) => return Err(Status::NotAFile),
            Err(Status::NotFound) => return Ok(Adoption::Absent),
            Err(status) => return Err(status),
        }
        match self.volume.lookup(dir, name) {
            Ok(_) => return Ok(Adoption::Kept),
            Err(Status::NotFound) => {}
            Err(status) => return Err(status),
        }
        self.volume.rename((home, name), (dir, name), false, now)?;
        Ok(Adoption::Moved)
    }

    /// Range chaque client admis de `table` dans son compte
    /// ([`Volume::account`]) : `home` et les dossiers privés des clients
    /// `partage` dans un compte commun, borné par la somme de leurs quotas ;
    /// le dossier privé de chaque client `prive` dans le sien, borné par
    /// son quota, à la place gardée. Ce qu'un volume d'avant y tenait est
    /// repris dans le compte. À valider par [`Server::commit`].
    pub fn account<'a>(&mut self, table: &[Admission<'a>], now: u64) -> Vec<Accounted<'a>> {
        let mut done = Vec::new();
        let mut taken = Vec::new();
        let private = |server: &Self, caller: u64| {
            server
                .private
                .iter()
                .find(|(c, _)| *c == caller)
                .map(|(_, dir)| *dir)
        };
        let shared: Vec<&Admission<'a>> =
            table.iter().filter(|a| a.space == Space::Shared).collect();
        if !shared.is_empty() {
            let quota = shared.iter().fold(
                Quota {
                    bytes: 0,
                    objects: 0,
                },
                |sum, a| Quota {
                    bytes: sum.bytes.saturating_add(a.quota.bytes),
                    objects: sum.objects.saturating_add(a.quota.objects),
                },
            );
            // Un dossier absent faute de pouvoir le faire chiffré : la
            // raison (clé, aléa) plutôt que « absent ».
            let missing = self.volume.can_seal().err().unwrap_or(Status::NotFound);
            let mut strangers = Vec::new();
            let mut withdrawn = false;
            let result = self
                .root_grant(SHARED_DIR, true)
                .map_err(|e| match e {
                    GrantError::Root(Status::NotFound) => missing,
                    GrantError::Root(status) => status,
                    _ => Status::NotFound,
                })
                .and_then(|home| {
                    let mut dirs = alloc::vec![(home.root, SHARED_DIR)];
                    for a in &shared {
                        let Some(dir) = private(self, a.caller) else {
                            continue;
                        };
                        if self.volume.enters(home.root, dir, &taken) {
                            dirs.push((dir, a.name));
                        } else {
                            // Le dossier plein d'un autre compte : ce
                            // client seul perd ses droits.
                            strangers.push(a.caller);
                        }
                    }
                    self.volume
                        .account(SHARED_DIR, &dirs, quota, false, &taken, now)
                });
            match result {
                Ok(account) => {
                    taken.push(account.id);
                    for a in &shared {
                        if strangers.contains(&a.caller) {
                            withdrawn |= self.withdraw(a, now);
                        } else if private(self, a.caller).is_some() {
                            self.unverified.retain(|c| *c != a.caller);
                        }
                    }
                }
                Err(_) => {
                    for a in &shared {
                        withdrawn |= self.withdraw(a, now);
                    }
                    let root = self.volume.root();
                    withdrawn |= self.unseal_withdraw(root, SHARED_DIR, now);
                }
            }
            done.push(Accounted {
                name: SHARED_DIR,
                quota,
                guarded: false,
                result,
                withdrawn,
            });
        }
        for admission in table.iter().filter(|a| a.space == Space::Private) {
            let missing = self.volume.can_seal().err().unwrap_or(Status::Denied);
            let result = private(self, admission.caller)
                .ok_or(missing)
                .and_then(|dir| {
                    self.volume.account(
                        admission.name,
                        &[(dir, admission.name)],
                        admission.quota,
                        true,
                        &taken,
                        now,
                    )
                });
            let mut withdrawn = false;
            match result {
                Ok(account) => {
                    taken.push(account.id);
                    self.unverified.retain(|c| *c != admission.caller);
                }
                Err(_) => withdrawn = self.withdraw(admission, now),
            }
            done.push(Accounted {
                name: admission.name,
                quota: admission.quota,
                guarded: true,
                result,
                withdrawn,
            });
        }
        done
    }

    /// Le compte d'`admission` a échoué : sur un volume chiffré, son
    /// dossier privé, s'il est vide, est retiré plutôt que validé hors de
    /// son domaine chiffré (0.21.4) ; il sera refait à la réadmission.
    fn withdraw(&mut self, admission: &Admission<'_>, now: u64) -> bool {
        let mut removed = false;
        let root = self.volume.root();
        if let Ok((prive, Kind::Directory)) = self.volume.lookup(root, PRIVATE_DIR)
            && self.unseal_withdraw(prive, admission.name, now)
        {
            self.private.retain(|(c, _)| *c != admission.caller);
            self.grants.retain(|(c, _)| *c != admission.caller);
            removed = true;
        }
        self.disown(admission.caller);
        removed
    }

    /// `caller` perd tout droit sur des données (compte en échec) :
    /// plus de droit propre tant qu'un compte ne l'a pas vérifié, ses
    /// poignées dérivées oubliées (étiquettes à révoquer), ses ouvertures
    /// fermées (relecture de la 0.21.4, m4).
    fn disown(&mut self, caller: u64) {
        if !self.unverified.contains(&caller) {
            self.unverified.push(caller);
        }
        let tags: Vec<u64> = self
            .derived
            .iter()
            .filter(|derived| derived.origin == caller)
            .map(|derived| derived.tag)
            .collect();
        for tag in tags {
            self.forget(tag);
        }
        self.sessions.retain(|session| session.caller != caller);
    }

    /// Retire le dossier vide `name` de `parent` sur un volume chiffré ;
    /// dit s'il l'a été. Plein, il reste (et reste sans droit).
    fn unseal_withdraw(&mut self, parent: u64, name: &[u8], now: u64) -> bool {
        self.volume.key_state().is_ok_and(|k| k != KeyState::Clear)
            && self.volume.remove(parent, name, now).is_ok()
    }

    /// Valide tout ce qui précède (dossiers faits, fichiers repris) ; rend
    /// la génération du volume.
    ///
    /// # Errors
    /// Le refus du volume.
    pub fn commit(&mut self) -> Result<u64, Status> {
        self.volume.sync()
    }

    /// Le volume servi.
    pub const fn volume(&self) -> &V {
        &self.volume
    }

    /// L'état des clés du volume servi (0.21.3 : le service dit qu'un
    /// compte attend le déverrouillage plutôt qu'un échec).
    ///
    /// # Errors
    /// Le refus du volume.
    pub fn key_state(&mut self) -> Result<KeyState, Status> {
        self.volume.key_state()
    }

    /// Le volume servi est-il un volume chiffré **d'avant la 0.21.8**,
    /// dont les comptes ne sont liés à personne ? À dire au journal à
    /// chaque admission : sur un tel volume, échanger hors ligne deux
    /// dossiers privés reste possible jusqu'au reformatage.
    pub fn serves_unbound_accounts(&mut self) -> bool {
        self.volume.key_state().is_ok_and(|k| k != KeyState::Clear)
            && self.volume.accounts_bound() == Ok(false)
    }

    /// Rend le volume.
    pub fn into_volume(self) -> V {
        self.volume
    }

    /// Le dossier `path` (depuis la racine du volume), comme droit.
    fn root_grant(&mut self, path: &[u8], write: bool) -> Result<Grant, GrantError> {
        let root = self.volume.root();
        match walk(&mut self.volume, root, path) {
            Ok((root, Kind::Directory)) => Ok(Grant { root, write }),
            Ok(_) => Err(GrantError::Root(Status::NotADirectory)),
            Err(status) => Err(GrantError::Root(status)),
        }
    }

    /// Donne à l'appelant `caller` le dossier `path` du volume, en écriture
    /// ou non. Un droit précédent est remplacé ; ses poignées restent ce
    /// qu'elles étaient.
    ///
    /// # Errors
    /// Voir [`GrantError`].
    pub fn grant(&mut self, caller: u64, path: &[u8], write: bool) -> Result<(), GrantError> {
        let grant = self.root_grant(path, write)?;
        if let Some(slot) = self.grants.iter_mut().find(|(c, _)| *c == caller) {
            slot.1 = grant;
        } else if self.grants.len() < GRANTS_MAX {
            self.grants.push((caller, grant));
        } else {
            return Err(GrantError::Full);
        }
        Ok(())
    }

    /// Donne à tout appelant sans droit propre le dossier `path`. Refusé
    /// sur un volume chiffré (0.21.4) : sans table, aucun compte ne
    /// vérifie que `path` est scellé, et tout appelant y écrirait peut-être
    /// en clair.
    ///
    /// # Errors
    /// [`GrantError::Root`] ; `Root(Denied)` sur un volume chiffré.
    pub fn grant_others(&mut self, path: &[u8], write: bool) -> Result<(), GrantError> {
        if self.volume.key_state().map_err(GrantError::Root)? != KeyState::Clear {
            return Err(GrantError::Root(Status::Denied));
        }
        self.others = Some(self.root_grant(path, write)?);
        Ok(())
    }

    fn grant_of(&self, caller: u64) -> Result<Grant, Status> {
        // Une étiquette dérivée vaut ce que le service lui a donné, ou rien
        // (jamais le droit des autres appelants).
        if caller & DERIVED != 0 {
            // Et jamais pour un appelant d'origine sans compte vérifié.
            return self
                .derived
                .iter()
                .find(|derived| derived.tag == caller)
                .filter(|derived| !self.unverified.contains(&derived.origin))
                .map(|derived| derived.grant)
                .ok_or(Status::Denied);
        }
        if self.unverified.contains(&caller) {
            return Err(Status::Denied);
        }
        self.grants
            .iter()
            .find(|(c, _)| *c == caller)
            .map(|(_, grant)| *grant)
            .or(self.others)
            .ok_or(Status::Denied)
    }

    /// Sert une demande de l'appelant `caller` (l'étiquette que le noyau
    /// donne) à l'heure `now` : rend les mots de la réponse, ses données
    /// dans `out` et leur longueur. Ne panique ni n'échoue : toute demande
    /// a sa réponse.
    pub fn serve(
        &mut self,
        caller: u64,
        words: Words,
        data: &[u8],
        now: u64,
        out: &mut [u8; DATA_MAX],
    ) -> (Words, usize) {
        let mut scratch = [0u8; DATA_MAX];
        self.serve_into(caller, words, data, now, out, &mut scratch)
    }

    /// [`Server::serve`], sur le tampon de travail `scratch`, effacé avant
    /// de rendre (il a pu porter la clé de secours).
    fn serve_into(
        &mut self,
        caller: u64,
        words: Words,
        data: &[u8],
        now: u64,
        out: &mut [u8; DATA_MAX],
        scratch: &mut [u8; DATA_MAX],
    ) -> (Words, usize) {
        self.given = None;
        let reply = Request::decode(words, data)
            .and_then(|request| self.answer(caller, &request, now, scratch))
            .unwrap_or_else(Reply::Refused);
        // Une part du vidage en attente, quelle que soit la demande et
        // qui la fasse : bornée, elle ne fait attendre personne longtemps.
        self.dig(now);
        // Un nom du volume que le protocole ne sait pas dire : abîmé.
        let encoded = reply
            .encode(out)
            .unwrap_or(([Status::Corrupted.code(), 0, 0, 0], 0));
        ardoise_proto::wipe(scratch);
        encoded
    }

    fn answer<'b>(
        &mut self,
        caller: u64,
        request: &Request<'_>,
        now: u64,
        scratch: &'b mut [u8; DATA_MAX],
    ) -> Result<Reply<'b>, Status> {
        if matches!(
            request,
            Request::KeyState
                | Request::Activate { .. }
                | Request::Unlock { .. }
                | Request::ChangePassphrase { .. }
                | Request::Rotate { .. }
                | Request::Lock
        ) {
            return self.keys(caller, request, now, scratch);
        }
        let grant = self.grant_of(caller)?;
        // Les noms des arbres en cours de vidage sont au service seul :
        // aucun chemin d'un client ne passe par eux (relecture de la
        // 0.22.0, M2).
        if self.volume.sweeps_replacements()
            && let Some(refusal) = reserved(&mut self.volume, grant.root, request)
        {
            return Err(refusal);
        }
        let owner = self.origin(caller);
        let writer = |allowed: bool| if allowed { Ok(()) } else { Err(Status::Denied) };
        match *request {
            Request::Open { path, flags } => self.open(caller, grant, path, flags, now),
            Request::Close { handle } => {
                let (session, slot) = self.locate(caller, handle)?;
                let emptied = self.sessions.get_mut(session).is_some_and(|s| {
                    if let Some(open) = s.open.get_mut(slot) {
                        *open = None;
                    }
                    s.open.iter().all(Option::is_none)
                });
                if emptied {
                    self.sessions.swap_remove(session);
                }
                Ok(Reply::Done)
            }
            Request::Read {
                handle,
                offset,
                len,
            } => {
                let open = self.opened(caller, handle)?;
                let buf = scratch
                    .get_mut(..usize::from(len))
                    .ok_or(Status::BadRequest)?;
                if open.kind != Kind::File {
                    return Err(Status::NotAFile);
                }
                let count = self.volume.read(open.id, offset, buf)?;
                Ok(Reply::Data(buf.get(..count).ok_or(Status::Io)?))
            }
            Request::Write {
                handle,
                offset,
                data,
            } => {
                let open = self.opened(caller, handle)?;
                writer(open.write)?;
                self.volume.write(open.id, offset, data, now)?;
                self.versions.touch(open.dir, now);
                Ok(Reply::Written(
                    u16::try_from(data.len()).map_err(|_| Status::BadRequest)?,
                ))
            }
            Request::Truncate { handle, size } => {
                let open = self.opened(caller, handle)?;
                writer(open.write)?;
                self.volume.truncate(open.id, size, now)?;
                self.versions.touch(open.dir, now);
                Ok(Reply::Done)
            }
            Request::List {
                handle,
                after,
                dated,
            } => {
                let open = self.opened(caller, handle)?;
                if open.kind != Kind::Directory {
                    return Err(Status::NotADirectory);
                }
                let mut name = [0u8; NAME_MAX];
                let mut last = [0u8; NAME_MAX];
                let mut skipped = None;
                // Chaque tour tait un reste de remplacement : borné, un
                // dossier qui en serait plein rend `Limit`.
                for _ in 0..SWEEP_MAX {
                    let from = match skipped {
                        Some(len) => last.get(..len).ok_or(Status::Corrupted)?,
                        None => after,
                    };
                    let Some((len, id)) = self.volume.next(open.id, from, &mut name)? else {
                        return Ok(Reply::End);
                    };
                    let found = name.get(..len).ok_or(Status::Corrupted)?;
                    let meta = self.volume.stat(id)?;
                    if !self.is_replacement(found, &meta) {
                        let kept = scratch.get_mut(..len).ok_or(Status::Corrupted)?;
                        kept.copy_from_slice(found);
                        return Ok(if dated {
                            Reply::DatedEntry { name: kept, meta }
                        } else {
                            Reply::Entry { name: kept, meta }
                        });
                    }
                    // Plus personne ne le tient : c'est un reste, retiré
                    // (au mieux ; tu de toute façon), ou un dossier en
                    // cours de vidage, fini de vider.
                    if !self.held(id) {
                        if meta.kind == Kind::Directory {
                            // Repris par parts, aux demandes suivantes.
                            self.bury(open.id, found, id, owner);
                        } else {
                            let _ = self.volume.remove(open.id, found, now);
                        }
                    }
                    last.get_mut(..len)
                        .ok_or(Status::Corrupted)?
                        .copy_from_slice(found);
                    skipped = Some(len);
                }
                Err(Status::Limit)
            }
            Request::Stat { handle, dated } => {
                let open = self.opened(caller, handle)?;
                Ok(meta_reply(self.volume.stat(open.id)?, dated))
            }
            Request::StatPath { path, dated } => {
                let (id, _) = walk(&mut self.volume, grant.root, path)?;
                Ok(meta_reply(self.volume.stat(id)?, dated))
            }
            Request::Space => Ok(Reply::Space(self.volume.space(grant.root)?)),
            Request::Copy {
                from,
                from_offset,
                to,
                to_offset,
                len,
            } => {
                let source = self.opened(caller, from)?;
                let target = self.opened(caller, to)?;
                if source.kind != Kind::File || target.kind != Kind::File {
                    return Err(Status::NotAFile);
                }
                writer(target.write)?;
                // Une copie sur elle-même ne relit pas ce qu'elle vient
                // d'écrire.
                let end = |offset: u64| offset.saturating_add(u64::from(len));
                if source.id == target.id
                    && from_offset < end(to_offset)
                    && to_offset < end(from_offset)
                {
                    return Err(Status::BadRequest);
                }
                // Jamais plus que la source n'avait au départ : une copie
                // d'un fichier sur lui-même, plus loin, l'agrandit en route.
                let size = self.volume.stat(source.id)?.size;
                let left = size.saturating_sub(from_offset);
                let len = u32::try_from(left).map_or(len, |left| left.min(len));
                if len == 0 {
                    return Ok(Reply::Copied(0));
                }
                let count =
                    self.volume
                        .copy((source.id, from_offset), (target.id, to_offset), len, now)?;
                self.versions.touch(target.dir, now);
                Ok(Reply::Copied(count))
            }
            Request::MakeDir { path } => {
                writer(grant.write)?;
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                self.volume.create(dir, name, Kind::Directory, now)?;
                self.versions.touch(dir, now);
                Ok(Reply::Done)
            }
            Request::Rename { from, to, replace } => {
                writer(grant.write)?;
                let from = parent(&mut self.volume, grant.root, from)?;
                let to = parent(&mut self.volume, grant.root, to)?;
                self.volume.rename(from, to, replace, now)?;
                self.versions.touch(from.0, now);
                self.versions.touch(to.0, now);
                Ok(Reply::Done)
            }
            Request::Remove { path } => {
                writer(grant.write)?;
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                self.volume.remove(dir, name, now)?;
                self.versions.touch(dir, now);
                Ok(Reply::Done)
            }
            Request::RemoveTree { path } => {
                writer(grant.write)?;
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                self.remove_tree(dir, name, owner, now)?;
                Ok(Reply::Done)
            }
            Request::Version { handle } => {
                let open = self.opened(caller, handle)?;
                if open.kind != Kind::Directory {
                    return Err(Status::NotADirectory);
                }
                Ok(Reply::Version(self.versions.of(open.id, now)))
            }
            Request::Sync => Ok(Reply::Synced {
                generation: self.volume.sync()?,
            }),
            Request::ReadLink { path } => {
                let (id, kind) = walk(&mut self.volume, grant.root, path)?;
                if kind != Kind::Link {
                    return Err(Status::NotALink);
                }
                let count = self.volume.read_link(id, scratch)?;
                Ok(Reply::Data(scratch.get(..count).ok_or(Status::Io)?))
            }
            Request::Derive { path, write } => {
                self.derive(caller, grant, path, write)?;
                Ok(Reply::Derived)
            }
            Request::Release => {
                if caller & DERIVED == 0 {
                    return Err(Status::Denied);
                }
                self.forget(caller);
                Ok(Reply::Done)
            }
            Request::Private { write } => {
                self.private(caller, write)?;
                Ok(Reply::Derived)
            }
            Request::KeyState
            | Request::Activate { .. }
            | Request::Unlock { .. }
            | Request::ChangePassphrase { .. }
            | Request::Rotate { .. }
            | Request::Lock => Err(Status::BadRequest),
        }
    }

    fn open(
        &mut self,
        caller: u64,
        grant: Grant,
        path: &[u8],
        flags: OpenFlags,
        now: u64,
    ) -> Result<Reply<'static>, Status> {
        let write = flags.contains(OpenFlags::WRITE);
        if write && !grant.write {
            return Err(Status::Denied);
        }
        // La case d'abord : une ouverture refusée faute de case ne crée ni
        // ne vide rien.
        let (session, slot) = self.free_slot(caller)?;
        let wanted = if flags.contains(OpenFlags::DIRECTORY) {
            Kind::Directory
        } else {
            Kind::File
        };
        let dir = match components(path).next() {
            Some(_) => parent(&mut self.volume, grant.root, path)?.0,
            None => 0,
        };
        let id = match walk(&mut self.volume, grant.root, path) {
            Ok(_) if flags.contains(OpenFlags::EXCLUSIVE) => return Err(Status::Exists),
            Ok((_, Kind::File)) if wanted == Kind::Directory => {
                return Err(Status::NotADirectory);
            }
            Ok((_, Kind::Directory)) if wanted == Kind::File => return Err(Status::NotAFile),
            // Ni suivi ni ouvert : un lien se lit par `ReadLink`.
            Ok((_, Kind::Link | Kind::Other)) => {
                return Err(if wanted == Kind::Directory {
                    Status::NotADirectory
                } else {
                    Status::NotAFile
                });
            }
            Ok((id, _)) => {
                if flags.contains(OpenFlags::TRUNCATE) {
                    self.volume.truncate(id, 0, now)?;
                    self.versions.touch(dir, now);
                }
                id
            }
            Err(Status::NotFound) if flags.contains(OpenFlags::CREATE) => {
                let (dir, name) = parent(&mut self.volume, grant.root, path)?;
                let id = self.volume.create(dir, name, Kind::File, now)?;
                self.versions.touch(dir, now);
                id
            }
            Err(status) => return Err(status),
        };
        let size = self.volume.stat(id)?.size;
        self.serial = self.serial.wrapping_add(1) & SERIAL_MASK;
        if self.serial == 0 {
            self.serial = 1;
        }
        let open = Open {
            serial: self.serial,
            id,
            kind: wanted,
            write,
            dir,
        };
        let handle = u32::try_from(slot)
            .ok()
            .and_then(|slot| slot.checked_add(1))
            .and_then(|low| Handle::new(self.serial << 8 | low))
            .ok_or(Status::TooManyHandles)?;
        let session = match session {
            Some(index) => self.sessions.get_mut(index),
            None => {
                self.sessions.push(Session {
                    caller,
                    open: [None; HANDLES_MAX],
                });
                self.sessions.last_mut()
            }
        };
        *session
            .and_then(|s| s.open.get_mut(slot))
            .ok_or(Status::TooManyHandles)? = Some(open);
        Ok(Reply::Opened {
            handle,
            kind: wanted,
            size,
        })
    }

    /// Une case libre pour `caller` : sa session (si elle existe) et la
    /// case.
    fn free_slot(&self, caller: u64) -> Result<(Option<usize>, usize), Status> {
        match self.sessions.iter().position(|s| s.caller == caller) {
            Some(index) => self
                .sessions
                .get(index)
                .and_then(|s| s.open.iter().position(Option::is_none))
                .map(|slot| (Some(index), slot))
                .ok_or(Status::TooManyHandles),
            // Sa session à lui, hors du compte commun.
            None if self.named(caller) => Ok((None, 0)),
            None => {
                let common = self.sessions.iter().filter(|s| !self.named(s.caller));
                if common.count() < CLIENTS_MAX {
                    Ok((None, 0))
                } else {
                    Err(Status::TooManyHandles)
                }
            }
        }
    }

    /// `caller` a-t-il un droit à son nom : un appelant admis, ou une
    /// poignée dérivée vivante ? Ceux-là sont en nombre borné
    /// ([`GRANTS_MAX`], [`DERIVED_MAX`]) et ont chacun leur session.
    fn named(&self, caller: u64) -> bool {
        if caller & DERIVED != 0 {
            self.derived.iter().any(|derived| derived.tag == caller)
        } else {
            self.grants.iter().any(|(c, _)| *c == caller)
        }
    }

    /// La session et la case de `handle`, s'il est ouvert par `caller`.
    fn locate(&self, caller: u64, handle: Handle) -> Result<(usize, usize), Status> {
        let raw = handle.raw();
        let slot = usize::try_from(raw & 0xFF)
            .ok()
            .and_then(|low| low.checked_sub(1))
            .ok_or(Status::BadHandle)?;
        let session = self
            .sessions
            .iter()
            .position(|s| s.caller == caller)
            .ok_or(Status::BadHandle)?;
        match self.sessions.get(session).and_then(|s| s.open.get(slot)) {
            Some(Some(open)) if open.serial == raw >> 8 => Ok((session, slot)),
            _ => Err(Status::BadHandle),
        }
    }

    /// `name` est-il le fichier d'à côté d'un remplacement (voir
    /// `Client::replace`) ou un dossier en cours de vidage (voir
    /// `Client::remove_tree`), sur un volume où ces noms sont réservés ?
    fn is_replacement(&self, name: &[u8], meta: &Metadata) -> bool {
        self.volume.sweeps_replacements()
            && ((meta.kind == Kind::File && name.ends_with(REPLACE_SUFFIX))
                || (meta.kind == Kind::Directory && name.starts_with(TREE_PREFIX)))
    }

    /// Supprime `name` de `dir` et tout ce qu'il contient (demande 7 de
    /// l'explorateur, 0.21.0). Un dossier est d'abord renommé sous un nom
    /// tu (`TREE_PREFIX` et son identifiant), en une opération : les
    /// clients ne le voient plus, entier, dès cet instant, et une
    /// validation le garde entier ou disparu. Puis il est vidé, des
    /// feuilles vers lui, **par parts bornées** ([`TREE_STEPS`] pas par
    /// demande servie, constat A11) : la demande est acquittée dès le
    /// renommage, et la place de l'arbre revient au fil des demandes
    /// suivantes, de qui que ce soit. Une coupure, ou plus de
    /// [`GRAVES_PER_ORIGIN`] arbres en attente pour la même origine,
    /// laisse un reste tu que le prochain listage de son dossier reprend.
    fn remove_tree(
        &mut self,
        dir: u64,
        name: &[u8],
        owner: Option<u64>,
        now: u64,
    ) -> Result<(), Status> {
        let (id, kind) = self.volume.lookup(dir, name)?;
        if kind != Kind::Directory {
            self.volume.remove(dir, name, now)?;
            self.versions.touch(dir, now);
            return Ok(());
        }
        // Déjà sous un nom tu (un volume où ces noms ne sont pas
        // réservés) : il le garde.
        let grave = if name.starts_with(TREE_PREFIX) {
            name.to_vec()
        } else {
            self.hide((dir, name), dir, id, now)?
        };
        self.versions.touch(dir, now);
        self.bury(dir, &grave, id, owner);
        Ok(())
    }

    /// Renomme le dossier `id` (`from`) sous un nom tu dans `into` ; rend
    /// ce nom. Le premier nom tu est celui de l'identifiant ; s'il est
    /// pris — par un reste que le disque portait déjà, puisqu'aucun client
    /// ne peut plus créer ces noms —, les suivants sont essayés
    /// ([`HIDDEN_NAMES`] en tout). Le vidage ne dépend donc pas d'un nom
    /// déjà occupé (relecture de la 0.22.0, M2).
    fn hide(
        &mut self,
        from: (u64, &[u8]),
        into: u64,
        id: u64,
        now: u64,
    ) -> Result<Vec<u8>, Status> {
        for attempt in 0..HIDDEN_NAMES {
            let hidden = grave_name(id, attempt);
            match self.volume.rename(from, (into, &hidden), false, now) {
                Ok(()) => return Ok(hidden),
                Err(Status::Exists) => {}
                Err(e) => return Err(e),
            }
        }
        Err(Status::Exists)
    }

    /// L'origine de `caller` pour les parts par appelant : l'appelant
    /// nommé dont il descend, `None` pour le droit commun.
    fn origin(&self, caller: u64) -> Option<u64> {
        let origin = self
            .derived
            .iter()
            .find(|derived| derived.tag == caller)
            .map_or(caller, |derived| derived.origin);
        self.grants
            .iter()
            .any(|(c, _)| *c == origin)
            .then_some(origin)
    }

    /// Retient l'arbre `id`, sous son nom tu dans `dir`, pour le vider,
    /// dans la part de `owner` ([`GRAVES_PER_ORIGIN`]).
    fn bury(&mut self, dir: u64, name: &[u8], id: u64, owner: Option<u64>) {
        let held = self.graves.iter().filter(|g| g.owner == owner).count();
        if held < GRAVES_PER_ORIGIN
            && self.graves.len() < GRAVES_MAX
            && !self.graves.iter().any(|g| g.id == id)
        {
            self.graves.push(Grave {
                dir,
                name: name.to_vec(),
                id,
                spent: 0,
                owner,
            });
        }
    }

    /// Arbres supprimés dont le service se souvient et qui restent à
    /// vider (au plus [`GRAVES_MAX`]).
    #[must_use]
    pub fn pending_trees(&self) -> usize {
        self.graves.len()
    }

    /// Une part du vidage du premier arbre en attente : au plus
    /// [`TREE_STEPS`] pas. Fini, en échec ou trop long pour être un arbre,
    /// il sort de la file (son reste, s'il en a, garde son nom tu) ; sinon
    /// il passe derrière les autres : chaque arbre avance à son tour
    /// (relecture de la 0.22.0, m3).
    fn dig(&mut self, now: u64) {
        if self.graves.is_empty() {
            return;
        }
        let mut grave = self.graves.remove(0);
        // Une part fait au plus `TREE_DEPTH` descentes de suite, donc au
        // moins autant de pas qui avancent ; ce qui avance : un objet
        // retiré, ou un dossier remonté (une fois chacun au plus). Au plus
        // quatre pas par objet du volume, donc : au-delà, l'arbre n'en est
        // pas un (constat A3 de l'audit du 2026-12-24).
        let bound = self.volume.objects_bound().saturating_mul(4);
        match self.empty_tree(grave.dir, &grave.name, grave.id, now) {
            Ok(true) => {}
            // Verrouillé : il attend le déverrouillage, sans rien dépenser.
            Err(Status::Locked) => self.graves.push(grave),
            Ok(false) => {
                grave.spent = grave.spent.saturating_add(TREE_STEPS as u64);
                if grave.spent <= bound {
                    self.graves.push(grave);
                }
            }
            // En échec : il sort de la file, son reste garde son nom tu.
            Err(_) => {}
        }
    }

    /// Vide le dossier `id`, nommé `name` dans `dir`, d'au plus
    /// [`TREE_STEPS`] pas, puis le retire ; `false` s'il en reste. Repris
    /// de zéro à chaque appel : ce qui est retiré l'est pour de bon, et
    /// rien n'est retenu d'un appel à l'autre (entre deux, un client peut
    /// avoir changé l'arbre).
    ///
    /// Repartir du haut coûte la profondeur : un arbre plus profond qu'une
    /// part ne serait jamais entamé. Un sous-dossier rencontré à
    /// [`TREE_DEPTH`] niveaux est donc **remonté** au pied de l'arbre, sous
    /// un nom tu libre ([`Server::hide`]), au lieu d'être descendu : un
    /// renommage, et la chaîne est coupée.
    fn empty_tree(&mut self, dir: u64, name: &[u8], id: u64, now: u64) -> Result<bool, Status> {
        // Parti entre-temps (ou jamais là) : rien à faire.
        match self.volume.lookup(dir, name) {
            Ok((found, Kind::Directory)) if found == id => {}
            Ok(_) | Err(Status::NotFound) => return Ok(true),
            Err(e) => return Err(e),
        }
        let mut stack: Vec<(u64, u64, Vec<u8>)> = alloc::vec![(id, dir, name.to_vec())];
        let mut buf = [0u8; NAME_MAX];
        for _ in 0..TREE_STEPS {
            let Some((top, up, top_name)) = stack.last().cloned() else {
                return Ok(true);
            };
            match self.volume.next(top, b"", &mut buf)? {
                None => {
                    self.volume.remove(up, &top_name, now)?;
                    stack.pop();
                }
                Some((len, child)) => {
                    let child_name = buf.get(..len).ok_or(Status::Corrupted)?.to_vec();
                    if self.volume.stat(child)?.kind == Kind::Directory {
                        if stack.len() < TREE_DEPTH {
                            stack.push((child, top, child_name));
                        } else {
                            self.hide((top, &child_name), id, child, now)?;
                        }
                    } else {
                        self.volume.remove(top, &child_name, now)?;
                    }
                }
            }
        }
        Ok(stack.is_empty())
    }

    /// Un client tient-il une poignée sur l'objet `id` ?
    fn held(&self, id: u64) -> bool {
        self.sessions
            .iter()
            .any(|session| session.open.iter().flatten().any(|open| open.id == id))
    }

    fn opened(&self, caller: u64, handle: Handle) -> Result<Open, Status> {
        let (session, slot) = self.locate(caller, handle)?;
        self.sessions
            .get(session)
            .and_then(|s| s.open.get(slot))
            .copied()
            .flatten()
            .ok_or(Status::BadHandle)
    }
}

/// Le nom tu sous lequel attend l'arbre supprimé `id` : le préfixe et
/// l'identifiant ; pour un essai `attempt` après le premier, un tiret et
/// son rang.
fn grave_name(id: u64, attempt: u8) -> Vec<u8> {
    let mut grave = TREE_PREFIX.to_vec();
    let hex = |n: u8| b"0123456789abcdef".get(usize::from(n & 0xF)).copied();
    for byte in id.to_be_bytes() {
        grave.extend(hex(byte.wrapping_shr(4)).into_iter().chain(hex(byte)));
    }
    if attempt > 0 {
        grave.push(b'-');
        grave.extend(hex(attempt.wrapping_shr(4)).into_iter().chain(hex(attempt)));
    }
    grave
}

/// Le refus d'une demande dont un chemin passe par un nom réservé aux
/// arbres en cours de vidage ([`TREE_PREFIX`]) : ce qui créerait un tel
/// nom est invalide, ce qui le chercherait ne trouve rien (ces dossiers
/// sont tus). `None` : aucun chemin de la demande n'y passe, ou celui
/// qu'elle cherche est un **fichier** de ce nom, qu'un volume d'avant la
/// 0.22.0 peut porter : le service n'en fait jamais, il reste à son
/// propriétaire (seconde relecture, n2).
fn reserved<V: Volume>(volume: &mut V, root: u64, request: &Request<'_>) -> Option<Status> {
    let hidden = |path: &[u8]| components(path).any(|name| name.starts_with(TREE_PREFIX));
    let (found, made) = match *request {
        Request::Open { path, flags } if flags.contains(OpenFlags::CREATE) => (None, Some(path)),
        Request::MakeDir { path } => (None, Some(path)),
        Request::Rename { from, to, .. } => (Some(from), Some(to)),
        Request::Open { path, .. }
        | Request::StatPath { path, .. }
        | Request::Remove { path }
        | Request::RemoveTree { path }
        | Request::ReadLink { path }
        | Request::Derive { path, .. } => (Some(path), None),
        _ => (None, None),
    };
    // Un chemin qui traverse un dossier tu finit toujours par `NotFound`.
    let through = |path: &[u8]| {
        let names = components(path).count();
        components(path)
            .take(names.saturating_sub(1))
            .any(|name| name.starts_with(TREE_PREFIX))
    };
    if let Some(path) = found.filter(|path| hidden(path))
        && (through(path)
            || !matches!(walk(volume, root, path), Ok((_, kind)) if kind != Kind::Directory))
    {
        Some(Status::NotFound)
    } else if made.is_some_and(hidden) {
        Some(Status::InvalidName)
    } else {
        None
    }
}

/// L'objet que `path` désigne depuis le dossier `root`.
fn walk<V: Volume>(volume: &mut V, root: u64, path: &[u8]) -> Result<(u64, Kind), Status> {
    let mut at = (root, Kind::Directory);
    for name in components(path) {
        // Ne descend que dans un dossier : un lien, même résolu par un
        // volume qui se tromperait, n'est jamais traversé.
        if at.1 != Kind::Directory {
            return Err(Status::NotADirectory);
        }
        at = volume.lookup(at.0, name)?;
    }
    if path.is_empty() {
        // Le sous-arbre lui-même : il peut avoir été supprimé.
        volume.stat(root)?;
    }
    Ok(at)
}

/// Le dossier parent de `path` et son dernier nom.
fn parent<'p, V: Volume>(
    volume: &mut V,
    root: u64,
    path: &'p [u8],
) -> Result<(u64, &'p [u8]), Status> {
    let (dir, name) = split_last(path).ok_or(Status::InvalidName)?;
    match walk(volume, root, dir)? {
        (id, Kind::Directory) => Ok((id, name)),
        _ => Err(Status::NotADirectory),
    }
}

/// Efface `data` (la demande reçue) et `out` (la réponse rendue) si la
/// demande `words` est une demande de clés (16 à 21), qui porte une phrase
/// ou rend une clé de secours ; rend vrai s'il l'a fait. La boucle d'un
/// service l'appelle après chaque réponse, et efface alors aussi sa page
/// de messages (0.21.1, relecture A3). Une autre demande n'en paie rien.
pub fn wipe_secrets(words: Words, data: &mut [u8], out: &mut [u8]) -> bool {
    if !ardoise_proto::is_key_request(words) {
        return false;
    }
    ardoise_proto::wipe(data);
    ardoise_proto::wipe(out);
    true
}

/// La réponse de métadonnées, datée si la demande l'était.
const fn meta_reply(meta: Metadata, dated: bool) -> Reply<'static> {
    if dated {
        Reply::DatedMeta(meta)
    } else {
        Reply::Meta(meta)
    }
}

#[cfg(test)]
mod tests {
    // Code d'essai : paniquer est sa façon d'échouer.
    #![allow(
        clippy::unwrap_used,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects
    )]

    use alloc::boxed::Box;

    use ardoise_core::{
        BuildOptions, Dir, EntropySource, FsWriter, MemDevice, RandomError, WriteOptions, build,
    };
    use ardoise_proto::{Hidden, Request};

    use super::*;

    struct Counter(u8);

    impl EntropySource for Counter {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
            for b in out {
                self.0 = self.0.wrapping_mul(29).wrapping_add(71);
                *b = self.0;
            }
            Ok(())
        }
    }

    /// Le tampon de travail du service, qui porte la clé de secours le
    /// temps de l'encoder, est effacé avant que [`Server::serve`] ne rende
    /// (0.21.1, relecture A3).
    #[test]
    #[cfg_attr(miri, ignore = "Argon2id de 64 Mio : hors de portée de Miri")]
    fn the_scratch_that_held_a_recovery_key_is_wiped() {
        let mut dev = MemDevice::new(1024);
        let opts = BuildOptions {
            total_blocks: 1024,
            uuid: [5; 16],
            time: 1,
            reserved_blocks: None,
        };
        build(&mut dev, &Dir::new(), &opts).unwrap();
        let mut w = FsWriter::mount(dev, WriteOptions::default()).unwrap();
        w.set_entropy(Box::new(Counter(1))).unwrap();
        let mut b = ardoise_core::Budget::new(1 << 16);
        w.create(
            ardoise_format::OBJ_ROOT,
            b"home",
            ardoise_format::ObjectKind::Directory,
            &mut b,
        )
        .unwrap();
        w.sync().unwrap();
        let mut server = Server::new(ArdoiseVolume::new(w));
        let table = parse_table(b"9:bureau:partage+cles:1M/64").unwrap();
        for admission in &table {
            server.admit(admission, 5).unwrap();
        }
        let mut data = [0u8; DATA_MAX];
        let mut out = [0u8; DATA_MAX];
        let mut scratch = [0u8; DATA_MAX];
        for request in [
            Request::Activate {
                phrase: Hidden(b"phrase d'essai"),
            },
            Request::Rotate {
                current: Hidden(b"phrase d'essai"),
                new: Hidden(b"autre phrase d'essai"),
            },
        ] {
            let (words, n) = request.encode(&mut data).unwrap();
            let (reply, len) = server.serve_into(9, words, &data[..n], 5, &mut out, &mut scratch);
            assert_eq!((reply[0], len), (0, RECOVERY_LEN), "{request:?}");
            assert!(out[..len].iter().any(|&b| b != 0));
            assert!(scratch.iter().all(|&b| b == 0), "{request:?}");
            if server.take_reformatted() {
                for admission in &table {
                    server.admit(admission, 5).unwrap();
                }
            }
        }
    }
}
