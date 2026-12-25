//! Les clés en écriture (0.19.0) : activer le chiffrement, changer de
//! phrase, tourner la clé maîtresse, créer un domaine chiffré ; sceller ce
//! que la validation écrit.
//!
//! Sous-module du moteur d'écriture (il en lit les champs privés). Activer,
//! changer de phrase et tourner valident aussitôt, et n'admettent aucune
//! modification en attente : une génération porte la table des clés et
//! tout ce qu'elle scelle, ou rien.

use alloc::boxed::Box;

use ardoise_format::{
    BITMAP_BITS, DomainKind, FIRST_USER_OBJECT, INCOMPAT_ENCRYPTION, KeySlot, KeyTable, OBJ_KEYS,
    OBJECT_NONCE_LEN, Seal, SlotKind, Superblock, bitmap_get, claimed_generation, erasing_block,
    positions,
};
use onyx_crypto::EntropySource;
use onyx_crypto::Key32;

use super::*;
use crate::build::{BuildOptions, Dir, build};
use crate::crypt::{self, Keyring, RECOVERY_KEY_LEN, Rng, Secret, draw, new_vmk, unwrap, wrap};

/// Indice de l'emplacement de la phrase, puis de la clé de secours, dans
/// une table neuve.
const PHRASE_SLOT: usize = 0;
const RECOVERY_SLOT: usize = 1;

/// Ce qu'une opération de clés **faite** (changement de phrase, rotation)
/// laisse de l'ancien secret sur le périphérique.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Old {
    /// Effacé : l'ancienne table des clés et tout ce que l'opération a
    /// libéré sont à zéro, vidage confirmé. L'ancien secret n'ouvre plus
    /// rien de ce que l'hôte peut relire.
    Erased,
    /// L'opération est faite et tient, l'effacement n'est pas confirmé :
    /// l'ancienne table des clés peut être encore sur le périphérique.
    /// Repris au montage suivant ([`FsWriter::old_keys`]).
    Left,
    /// Rotation d'issue **incertaine** : au démarrage suivant, l'ancien
    /// secret ou le nouveau ouvrira, garder les deux. La clé de secours
    /// rendue avec est celle qui vaudra si c'est le nouveau, et elle ne
    /// sera plus jamais rendue (troisième relecture, P1). Un changement de
    /// phrase, qui n'a rien à rendre, dit [`Error::Unsettled`].
    Unsettled,
}

/// Ce que la validation d'une opération de clés laisse à qui la conclut,
/// noté juste avant d'écrire les superblocs : si le périphérique refuse
/// ensuite, le primaire peut être posé, et il faut encore savoir quoi
/// effacer et à quoi le comparer (relectures de la 0.22.0, M1 et n6).
#[derive(Debug, Default)]
pub(crate) struct Posed {
    /// Les plages que la validation a libérées.
    pub(crate) runs: Vec<(u64, u64)>,
    /// Le superbloc primaire qu'elle allait écrire ; `None` : elle a
    /// échoué avant.
    pub(crate) sb: Option<Superblock>,
    /// Où elle a écrit la table des clés neuve.
    pub(crate) table: Option<u64>,
}

/// Ce qu'une validation refusée a pourtant posé.
enum Landed {
    /// Rien, ni le primaire ni le miroir : la génération d'avant est la
    /// seule.
    No,
    /// Le superbloc primaire de la génération visée, relu.
    Yes(Superblock),
    /// Une des deux places ne se relit pas, ou porte cette génération
    /// sans que le primaire soit celui qui a été écrit.
    Unknown,
}

/// Un morceau prêt à écrire : tampon, plage, sceau s'il est chiffré.
pub(crate) type Piece = (Rc<Vec<u8>>, usize, usize, Option<Seal>);

/// Scelle, pour un fichier chiffré, le morceau `bytes[from..to]` (premier
/// bloc logique `logical`) ; rend le tampon à écrire, sa plage et le sceau.
/// Un fichier en clair passe tel quel.
pub(crate) fn seal_piece<D: BlockDevice>(
    fs: &Filesystem<D>,
    rng: &mut Option<Rng>,
    node: &ObjectNode,
    logical: u32,
    bytes: &Rc<Vec<u8>>,
    from: usize,
    to: usize,
) -> Result<Piece, Error> {
    let Some(place) = fs.place(node) else {
        return Ok((bytes.clone(), from, to, None));
    };
    let keys = fs.keyring()?;
    let rng = rng.as_mut().ok_or(Error::NoEntropy)?;
    let mut buf = bytes.get(from..to).ok_or(Error::TooLarge)?.to_vec();
    let seal = place.seal_extent(keys, rng, logical, &mut buf)?;
    let len = buf.len();
    Ok((Rc::new(buf), 0, len, Some(seal)))
}

/// Les données en ligne d'un fichier telles qu'elles s'écrivent : scellées
/// s'il est chiffré.
pub(crate) fn seal_inline<D: BlockDevice>(
    fs: &Filesystem<D>,
    rng: &mut Option<Rng>,
    node: &ObjectNode,
    plain: Vec<u8>,
) -> Result<Vec<u8>, Error> {
    let Some(place) = fs.place(node) else {
        return Ok(plain);
    };
    let rng = rng.as_mut().ok_or(Error::NoEntropy)?;
    place.seal_inline(fs.keyring()?, rng, &plain)
}

/// Remplace chaque étendue validée du fichier `o` par son clair en
/// mémoire : la validation le scellera sous les clés du moment.
fn unseal_all<D: BlockDevice>(
    fs: &Filesystem<D>,
    o: &mut Obj,
    budget: &mut Budget,
) -> Result<(), Error> {
    let Obj {
        node, body, dead, ..
    } = o;
    let Body::File(f) = body else {
        return Err(Error::NotAFile);
    };
    for e in &mut f.exts {
        if let Ext::Old(x) = e {
            let plain = fs.read_extent(x, node, budget)?;
            dead.push((x.physical, u64::from(x.length)));
            f.fresh = f.fresh.saturating_add(u64::from(x.length));
            *e = Ext::New(x.logical, Rc::new(plain));
        }
    }
    Ok(())
}

impl<D: BlockDeviceMut> FsWriter<D> {
    /// Donne au moteur sa source d'aléa (nonces, clés, sels). Sans elle,
    /// rien de chiffré ne s'écrit ([`Error::NoEntropy`]).
    ///
    /// # Errors
    /// [`Error::NoEntropy`] si la source refuse dès le premier tirage.
    pub fn set_entropy(&mut self, source: Box<dyn EntropySource>) -> Result<(), Error> {
        self.rng = Some(crypt::rng(source)?);
        Ok(())
    }

    /// Le domaine `domain` chiffre-t-il ?
    pub(crate) fn encrypted_domain(&self, domain: u32) -> bool {
        usize::try_from(domain)
            .ok()
            .and_then(|i| self.domains.get(i))
            .is_some_and(Domain::encrypted)
    }

    /// Nonce d'un fichier neuf du domaine `domain` : aucun en clair ; tiré
    /// de l'aléa, déverrouillé, dans un domaine chiffré.
    pub(crate) fn new_object_nonce(
        &mut self,
        domain: u32,
    ) -> Result<Option<[u8; OBJECT_NONCE_LEN]>, Error> {
        if !self.encrypted_domain(domain) {
            return Ok(None);
        }
        self.fs.keyring()?;
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        crypt::object_nonce(rng).map(Some)
    }

    /// Le nom stocké de `name` dans le dossier `dir` pour l'objet `object`
    /// de genre `kind` : lui-même dans un dossier en clair, scellé sous un
    /// nonce neuf dans un dossier aux noms chiffrés (0.21.0).
    pub(crate) fn store_name(
        &mut self,
        dir: u64,
        name: &[u8],
        object: u64,
        kind: ObjectKind,
        budget: &mut Budget,
    ) -> Result<Vec<u8>, Error> {
        match self.dir_names(dir, budget)? {
            None => Ok(name.to_vec()),
            Some(names) => {
                let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
                names.seal(rng, name, object, kind)
            }
        }
    }

    /// Nonce d'un dossier vide qui entre dans un domaine chiffré : ses noms
    /// seront chiffrés. L'aléa suffit, sans clé : un compte se fait au
    /// démarrage, volume verrouillé.
    pub(crate) fn fresh_nonce(&mut self) -> Result<[u8; OBJECT_NONCE_LEN], Error> {
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        crypt::object_nonce(rng)
    }

    /// L'objet `id` est-il rangé sous la clé d'un domaine chiffré (nonce
    /// d'objet posé : noms d'un dossier, contenu d'un fichier),
    /// modifications en attente comprises (0.21.4) ? Un dossier entré non
    /// vide dans un domaine chiffré garde ses noms en clair : non.
    ///
    /// # Errors
    /// [`Error::NotFound`]…
    pub fn sealed(&self, id: u64, budget: &mut crate::Budget) -> Result<bool, Error> {
        let nonce = match self.dirty.get(&id) {
            Some(o) if o.removed => return Err(Error::NotFound),
            Some(o) => o.node.object_nonce.is_some(),
            None => self.fs.node(id, budget)?.object_nonce.is_some(),
        };
        let domain = self.stat(id, budget)?.domain;
        Ok(nonce && self.encrypted_domain(domain))
    }

    /// Lie le dossier `dir`, scellé et **vide**, à `label` (0.21.8) : son
    /// nonce devient celui que [`FsWriter::names_bound`] attend pour ce
    /// nom. Le service lie ainsi le dossier du haut de chaque compte à qui
    /// il sert : l'entrée en clair qui y mène ne se détourne plus vers le
    /// dossier d'un autre. Sans clé (un compte se fait verrouillé).
    ///
    /// # Errors
    /// [`Error::NotADirectory`], [`Error::NotEncrypted`] (noms en clair),
    /// [`Error::NotEmpty`] (des noms y sont scellés sous l'ancien nonce).
    pub fn bind_names(
        &mut self,
        dir: u64,
        label: &[u8],
        budget: &mut crate::Budget,
    ) -> Result<(), Error> {
        let nonce = crypt::bound_nonce(&self.fs.sb.uuid, dir, label)?;
        self.atomically(|w| {
            let o = w.obj_mut(dir, budget)?;
            if o.node.kind != ObjectKind::Directory {
                return Err(Error::NotADirectory);
            }
            if o.node.object_nonce.is_none() {
                return Err(Error::NotEncrypted);
            }
            if o.node.size != 0 {
                return Err(Error::NotEmpty);
            }
            o.node.object_nonce = Some(nonce);
            Ok(())
        })
    }

    /// Le nonce qui lie `dir` à `label` : valeur publique, que chacun
    /// recalcule (les essais s'en servent pour jouer l'attaquant qui
    /// l'écrit lui-même).
    ///
    /// # Errors
    /// [`Error::InvalidName`] (nom vide).
    pub fn bound_nonce(
        &self,
        dir: u64,
        label: &[u8],
    ) -> Result<[u8; ardoise_format::OBJECT_NONCE_LEN], Error> {
        crypt::bound_nonce(&self.fs.sb.uuid, dir, label)
    }

    /// Le dossier `dir` est-il lié à `label` ([`FsWriter::bind_names`]),
    /// modifications en attente comprises ? Se lit sans clé. Un nonce
    /// réécrit hors ligne pour répondre oui ne donne rien : les noms du
    /// dossier, scellés sous l'ancien, ne s'ouvrent plus.
    ///
    /// # Errors
    /// [`Error::NotFound`]…
    pub fn names_bound(
        &self,
        dir: u64,
        label: &[u8],
        budget: &mut crate::Budget,
    ) -> Result<bool, Error> {
        let nonce = match self.dirty.get(&dir) {
            Some(o) if o.removed => return Err(Error::NotFound),
            Some(o) => o.node.object_nonce,
            None => self.fs.node(dir, budget)?.object_nonce,
        };
        Ok(nonce == Some(crypt::bound_nonce(&self.fs.sb.uuid, dir, label)?))
    }

    /// Les comptes de ce volume sont-ils tous liés (0.21.8) ? Vrai d'un
    /// volume activé depuis la 0.21.8 : la version de sa clé maîtresse
    /// porte [`crypt::BOUND_KEY_VERSION`]. Verrouillé, la réponse est lue
    /// de la table des clés telle qu'elle est ; déverrouillé, elle est
    /// authentifiée (la version est liée à chaque emplacement ouvert).
    ///
    /// # Errors
    /// Table des clés illisible.
    pub fn accounts_bound(&self) -> Result<bool, Error> {
        // Déverrouillé : la version que l'emplacement ouvert authentifie,
        // pas celle relue du disque (troisième relecture, m4).
        let version = match &self.fs.keys {
            Some(ring) => Some(ring.version()),
            None => self.fs.key_table()?.and_then(|t| t.version()),
        };
        Ok(version.is_some_and(|v| v & crypt::BOUND_KEY_VERSION != 0))
    }

    /// Le propriétaire du compte de `name`, pour le champ `application`
    /// de son domaine ([`FsWriter::create_encrypted_domain`]) : tiré du
    /// nom, jamais zéro.
    ///
    /// # Errors
    /// [`Error::InvalidName`] (nom vide).
    pub fn owner_id(&self, name: &[u8]) -> Result<u64, Error> {
        crypt::owner_id(&self.fs.sb.uuid, name)
    }

    /// Peut-on faire ici un objet chiffré (0.21.4) ? Toujours sur un volume
    /// en clair, où rien n'est à chiffrer ; sur un volume chiffré, il faut
    /// la clé ([`Error::Locked`]) et de l'aléa ([`Error::NoEntropy`]).
    /// Le service n'y crée rien tant que la réponse est non : sur un volume
    /// chiffré, rien ne se fait en clair faute de pouvoir le chiffrer.
    ///
    /// # Errors
    /// [`Error::Locked`], [`Error::NoEntropy`], table des clés illisible.
    pub fn can_seal(&self) -> Result<(), Error> {
        match self.fs.key_state()? {
            crate::KeyState::Clear => Ok(()),
            crate::KeyState::Locked => Err(Error::Locked),
            crate::KeyState::Unlocked if self.rng.is_none() => Err(Error::NoEntropy),
            crate::KeyState::Unlocked => Ok(()),
        }
    }

    /// État du chiffrement du volume.
    ///
    /// # Errors
    /// Table des clés illisible.
    pub fn key_state(&self) -> Result<crate::KeyState, Error> {
        self.fs.key_state()
    }

    /// Déverrouille le volume : voir [`Filesystem::unlock`]. Les domaines
    /// chiffrés créés depuis la dernière validation reçoivent aussi leur
    /// clé.
    ///
    /// # Errors
    /// Celles de [`Filesystem::unlock`].
    pub fn unlock(&mut self, secret: Secret<'_>) -> Result<(), Error> {
        let table = self.fs.key_table()?.ok_or(Error::NotEncrypted)?;
        let (version, vmk) = unwrap(&self.fs.sb.uuid, &table, secret)?;
        let mut ring = Keyring::new(self.fs.sb.uuid, version, vmk);
        self.derive(&mut ring)?;
        self.fs.keys = Some(ring);
        Ok(())
    }

    /// Reverrouille le volume ; les modifications en attente d'un fichier
    /// chiffré ne pourraient plus se valider : refusé s'il y en a.
    ///
    /// # Errors
    /// [`Error::NotEmpty`] si des modifications attendent.
    pub fn lock(&mut self) -> Result<(), Error> {
        if self.pending() {
            return Err(Error::NotEmpty);
        }
        self.fs.lock();
        Ok(())
    }

    /// Dérive dans `ring` la clé de chaque domaine chiffré, ceux en
    /// attente compris.
    fn derive(&self, ring: &mut Keyring) -> Result<(), Error> {
        for (i, d) in self.domains.iter().enumerate() {
            if !d.encrypted() {
                continue;
            }
            if d.key_version != ring.version() {
                return Err(corrupt(0, OBJ_DOMAINS)(FormatError::CipherMismatch));
            }
            ring.add_domain(u32::try_from(i).map_err(|_| Error::TooLarge)?, d)?;
        }
        Ok(())
    }

    /// Crée un domaine de quota chiffré vide ; rend son numéro. Ce qui y
    /// sera créé sera chiffré sous sa clé. Verrouillé, le domaine se crée
    /// (il ne porte que la version de la clé maîtresse) ; sa clé se dérive
    /// au déverrouillage.
    ///
    /// # Errors
    /// [`Error::NotEncrypted`] (volume en clair), et celles de
    /// [`FsWriter::create_domain`].
    pub fn create_encrypted_domain(
        &mut self,
        limit: u64,
        user: u64,
        application: u64,
        kind: DomainKind,
    ) -> Result<u32, Error> {
        let table = self.fs.key_table()?.ok_or(Error::NotEncrypted)?;
        let version = table.version().ok_or(Error::NotEncrypted)?;
        let index = self.create_domain(limit, user, application, kind)?;
        let i = usize::try_from(index).map_err(|_| Error::TooLarge)?;
        let d = self.domains.get_mut(i).ok_or(Error::UnknownDomain)?;
        d.cipher = ardoise_format::CIPHER_XCHACHA20_POLY1305;
        d.key_version = version;
        let d = *d;
        if let Some(ring) = self.fs.keys.as_mut() {
            ring.add_domain(index, &d)?;
        }
        Ok(index)
    }

    /// Active le chiffrement d'un volume en clair : clé maîtresse neuve,
    /// un emplacement pour la phrase, un pour la clé de secours, tirée de
    /// l'aléa et rendue **une seule fois** ; le volume reste déverrouillé.
    /// Valide aussitôt. Ce qui existait reste en clair : on active un
    /// volume neuf (le serveur reformate la partition d'abord), puis les
    /// domaines privés se créent chiffrés.
    ///
    /// # Errors
    /// [`Error::Exists`] (déjà chiffré), [`Error::NotEmpty`]
    /// (modifications en attente), [`Error::BadSecret`] (phrase vide),
    /// [`Error::NoEntropy`], et celles de [`FsWriter::sync`].
    pub fn activate(&mut self, phrase: &[u8]) -> Result<[u8; RECOVERY_KEY_LEN], Error> {
        if self.fs.sb.encrypted() {
            return Err(Error::Exists);
        }
        self.quiet()?;
        let uuid = self.fs.sb.uuid;
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        let fresh = Fresh::draw(&uuid, phrase, rng)?;
        self.install(fresh)
    }

    /// Pose la table des clés de `fresh` et valide : la part de
    /// l'activation qui ne tire plus d'aléa.
    fn install(&mut self, fresh: Fresh) -> Result<[u8; RECOVERY_KEY_LEN], Error> {
        let Fresh {
            vmk,
            recovery,
            table,
        } = fresh;
        let version = crypt::FIRST_KEY_VERSION;
        let r = self.put_table(&table, true).and_then(|()| {
            self.incompat = INCOMPAT_ENCRYPTION;
            self.sync()
        });
        self.incompat = 0;
        if let Err(e) = r {
            self.discard()?;
            return Err(e);
        }
        self.fs.keys = Some(Keyring::new(self.fs.sb.uuid, version, vmk));
        // Copiée hors du tas au dernier moment : jusque-là, la clé est dans
        // un `Key32` d'Onyx, effacé à sa chute sur tous les chemins.
        Ok(*recovery.expose())
    }

    /// Reformate le périphérique en volume **neuf** (UUID tiré de l'aléa,
    /// réserve par défaut, heure `time`) puis l'active ([`Self::activate`]) :
    /// tout ce que tenait le volume est perdu, modifications en attente
    /// comprises, et chaque bloc du périphérique est remis à zéro avant
    /// la construction (un temps proportionnel à sa taille). C'est ce que
    /// fait le serveur à l'activation (décision du 2026-12-22 : la
    /// partition d'essai est reformatée, pas convertie).
    /// Passé le début de l'écriture, un échec laisse le moteur en lecture
    /// seule : l'ancien volume n'est plus, le nouveau n'est pas sûr.
    ///
    /// # Errors
    /// [`Error::ReadOnly`], [`Error::BadSecret`] (phrase vide),
    /// [`Error::NoEntropy`], [`Error::Io`] (construction refusée), et
    /// celles de [`Self::activate`].
    pub fn reformat_encrypted(
        &mut self,
        phrase: &[u8],
        time: u64,
    ) -> Result<[u8; RECOVERY_KEY_LEN], Error> {
        self.reformat_encrypted_watched(phrase, time, &mut |_, _| {})
    }

    /// [`Self::reformat_encrypted`], qui appelle `watch` à la fin de
    /// chaque étape ([`Activation`]), tout ce qu'elle a écrit déjà vidé
    /// sur le périphérique (0.21.2 : journal du service, point d'arrêt
    /// des essais de coupure). `watch` reçoit le périphérique tel qu'une
    /// coupure à cet instant le laisserait ; il ne voit aucun secret.
    ///
    /// # Errors
    /// Celles de [`Self::reformat_encrypted`].
    pub fn reformat_encrypted_watched(
        &mut self,
        phrase: &[u8],
        time: u64,
        watch: &mut dyn FnMut(Activation, &D),
    ) -> Result<[u8; RECOVERY_KEY_LEN], Error> {
        self.reformat_encrypted_onto(phrase, time, &Dir::default(), watch)
    }

    /// [`Self::reformat_encrypted_watched`], dont le volume neuf porte,
    /// dès sa construction (étape [`Activation::Built`]), l'arbre `root`
    /// **en clair** (0.21.3 : `system/version` d'`ardoised`). Rien de ce
    /// qui doit être chiffré n'y a sa place (`home`, `prive`) : ce qui y
    /// est construit reste en clair, au domaine 0.
    ///
    /// # Errors
    /// Celles de [`Self::reformat_encrypted`].
    pub fn reformat_encrypted_onto(
        &mut self,
        phrase: &[u8],
        time: u64,
        root: &Dir,
        watch: &mut dyn FnMut(Activation, &D),
    ) -> Result<[u8; RECOVERY_KEY_LEN], Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if phrase.is_empty() {
            return Err(Error::BadSecret);
        }
        // Tout l'aléa d'abord, Argon2id compris : passé la première
        // écriture, plus rien ne peut manquer faute d'aléa (relecture A2).
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        let uuid = draw::<16>(rng)?;
        let fresh = Fresh::draw(&uuid, phrase, rng)?;
        watch(Activation::Drawn, &self.fs.dev);
        let opts = BuildOptions {
            total_blocks: self.fs.dev.block_count(),
            uuid,
            time,
            reserved_blocks: None,
        };
        self.read_only = true;
        // D'abord la marque d'un effacement en cours, au bloc 0, vidée :
        // dès cet instant la partition n'est plus un volume, et une
        // coupure, où qu'elle tombe ensuite, la fait reformater au
        // démarrage suivant (`ardoise_disk::examine`). Sans elle, une
        // marque de superbloc restée ailleurs — le miroir d'un volume
        // plus petit que sa partition, une image d'Ardoise rangée dans un
        // fichier — la faisait dire abîmée, et refuser pour toujours
        // (relecture de la 0.22.0, M4).
        self.fs
            .dev
            .write_block(0, &erasing_block())
            .and_then(|()| self.fs.dev.flush())
            .map_err(|_| Error::Io)?;
        // Puis les autres superblocs de l'ancien volume, à ses places et
        // à celles de la partition : la construction n'en écrit que deux,
        // et une génération plus haute l'emporterait. Un à un, vidé
        // chacun, du plus ancien au plus récent : coupé en route, un outil
        // qui monterait l'image sans regarder la marque la trouve à sa
        // dernière génération, jamais à une plus ancienne (relecture A1).
        let mut places = positions(opts.total_blocks).to_vec();
        places.extend(positions(self.fs.sb.total_blocks));
        places.sort_unstable();
        places.dedup();
        let mut copies = Vec::new();
        for at in places.into_iter().filter(|&at| at != 0) {
            let mut block = [0; BLOCK_SIZE];
            self.fs
                .dev
                .read_block(at, &mut block)
                .map_err(|_| Error::Io)?;
            copies.push((claimed_generation(&block), at));
        }
        copies.sort_unstable();
        for (_, at) in copies {
            self.fs
                .dev
                .write_block(at, &[0; BLOCK_SIZE])
                .map_err(|_| Error::Io)?;
            self.fs.dev.flush().map_err(|_| Error::Io)?;
        }
        watch(Activation::SuperblocksWiped, &self.fs.dev);
        // Puis tout le reste, le bloc 0 excepté (il garde la marque
        // jusqu'à la fin de la construction) : ce que l'ancien volume
        // tenait en clair (fichiers, versions remplacées, blocs libérés)
        // ne survit pas sur la partition. Coupé ici, elle est reformatée
        // au démarrage suivant, en clair, par-dessus ce qui n'était pas
        // encore effacé : l'activation est à redemander, qui efface tout.
        // Une mémoire flash peut garder des copies anciennes hors
        // d'atteinte de l'hôte.
        for at in 1..opts.total_blocks {
            self.fs
                .dev
                .write_block(at, &[0; BLOCK_SIZE])
                .map_err(|_| Error::Io)?;
        }
        self.fs.dev.flush().map_err(|_| Error::Io)?;
        watch(Activation::BlocksWiped, &self.fs.dev);
        build(&mut self.fs.dev, root, &opts).map_err(|_| Error::Io)?;
        watch(Activation::Built, &self.fs.dev);
        let (sb, report) = Filesystem::find(&self.fs.dev)?;
        self.fs.sb = sb;
        self.fs.report = report;
        self.fs.keys = None;
        self.domains = self.fs.load_domains()?;
        self.committed_domains = self.domains.len();
        self.dirty.clear();
        self.dirty_domains.clear();
        self.guarded.clear();
        self.next_object = sb.next_object;
        self.clock = time;
        self.cursor = 2;
        self.gross = 0;
        self.mem = 0;
        self.read_only = false;
        let recovery = self.install(fresh)?;
        watch(Activation::Activated, &self.fs.dev);
        Ok(recovery)
    }

    /// Change la phrase : l'emplacement que `current` ouvre reçoit la
    /// clé maîtresse sous `new`. La clé de secours ne change pas. Valide
    /// aussitôt, puis efface l'ancienne table des clés ; rend ce qu'il
    /// reste de l'ancienne phrase ([`Old`]).
    ///
    /// # Errors
    /// [`Error::NotEncrypted`], [`Error::BadSecret`] (`current` n'ouvre
    /// rien, ou `new` vide), [`Error::NotEmpty`], [`Error::NoEntropy`],
    /// celles de [`FsWriter::sync`] (rien n'a changé : l'ancienne phrase
    /// ouvre encore, seule), et [`Error::Unsettled`] (le périphérique n'a
    /// pas confirmé : l'une ou l'autre phrase ouvrira).
    pub fn change_passphrase(&mut self, current: &[u8], new: &[u8]) -> Result<Old, Error> {
        let mut table = self.fs.key_table()?.ok_or(Error::NotEncrypted)?;
        self.quiet()?;
        let uuid = self.fs.sb.uuid;
        let (index, version, vmk) = phrase_slot(&uuid, &table, current)?;
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        let slot = wrap(&uuid, index, version, &vmk, Secret::Passphrase(new), rng)?;
        // L'emplacement neuf est vérifié par une ouverture avant d'être
        // écrit : une phrase qui n'ouvrirait rien ne remplace pas l'autre.
        let mut one = KeyTable::default();
        put_slot(&mut one, index, slot);
        let (_, _, check) = phrase_slot(&uuid, &one, new)?;
        if check.expose() != vmk.expose() {
            return Err(Error::BadSecret);
        }
        put_slot(&mut table, index, slot);
        let old = self.before_keys()?;
        let r = self
            .put_table(&table, false)
            .and_then(|()| self.sync().map(|_| ()));
        self.conclude(r, &old)
    }

    /// Tourne la clé maîtresse : clé neuve (version suivante), table neuve
    /// (phrase `new`, clé de secours neuve, rendue une seule fois), et
    /// chaque fichier chiffré relu puis rescellé, le tout en **une**
    /// génération ; un refus (mémoire en attente, place, quota) n'écrit
    /// rien et garde les anciennes clés. Puis l'ancienne table et les
    /// anciens chiffrés sont effacés, et une seconde génération remplace
    /// le superbloc d'avant. Le volume reste déverrouillé.
    ///
    /// La clé de secours est rendue dès que la génération neuve peut être
    /// celle du démarrage suivant. Avec elle, ce qu'il reste de l'ancien
    /// secret ([`Old`]) : [`Old::Unsettled`] si le périphérique n'a pas
    /// confirmé — cette clé ou l'ancienne ouvrira.
    ///
    /// # Errors
    /// [`Error::NotEncrypted`], [`Error::BadSecret`], [`Error::NotEmpty`],
    /// [`Error::NoEntropy`], [`Error::PendingLimit`], [`Error::NoSpace`],
    /// celles de [`FsWriter::sync`] (rien n'a changé). Jamais
    /// [`Error::Unsettled`].
    pub fn rotate(
        &mut self,
        current: &[u8],
        new: &[u8],
    ) -> Result<([u8; RECOVERY_KEY_LEN], Old), Error> {
        let table = self.fs.key_table()?.ok_or(Error::NotEncrypted)?;
        self.quiet()?;
        let uuid = self.fs.sb.uuid;
        let (old, vmk) = unwrap(&uuid, &table, Secret::Passphrase(current))?;
        let mut ring = Keyring::new(uuid, old, vmk);
        self.derive(&mut ring)?;
        let version = crypt::next_key_version(old)?;
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        let vmk = new_vmk(rng)?;
        // Sur le tas, effacée à sa chute par Onyx (relecture de Silex
        // 0.45.0) : un retour anticipé ne laisse pas de copie.
        let recovery = Key32::random(rng).map_err(|_| Error::NoEntropy)?;
        let fresh = self.fresh_table(version, &vmk, new, recovery.expose())?;
        let before = self.before_keys()?;
        let generation = self.fs.sb.generation;
        let previous = self.fs.keys.replace(ring);
        let r = self.rekey(version, vmk, &fresh);
        let done = self.conclude(r, &before);
        if self.fs.sb.generation == generation {
            // Rien de la rotation n'est monté : le moteur garde les clés
            // de la génération qu'il sert.
            self.fs.keys = previous;
        }
        let left = match done {
            Err(Error::Unsettled) => Old::Unsettled,
            done => done?,
        };
        Ok((*recovery.expose(), left))
    }

    /// Avant une opération de clés : où se tient la table des clés qu'elle
    /// remplace. Demande aussi à la validation de noter ce qu'elle pose et
    /// libère ([`Posed`]).
    fn before_keys(&mut self) -> Result<Pointer, Error> {
        let old = self.fs.node_pointer_any(OBJ_KEYS, &mut Budget::new(16))?;
        self.posed = Some(Posed::default());
        Ok(old)
    }

    /// Conclut une opération de clés dont la validation a rendu `r`
    /// (relecture de la 0.22.0, M1). Une réussite n'est dite que si la
    /// génération neuve tient sur le périphérique, vidage confirmé ;
    /// [`Old::Erased`], que si l'ancienne table et tout ce que la
    /// validation a libéré sont à zéro, vidage confirmé là aussi.
    ///
    /// Quand la validation a échoué :
    /// - rien de cette génération n'est lisible : l'opération n'est pas faite,
    ///   l'erreur de la validation est rendue, les anciens secrets ouvrent
    ///   seuls ;
    /// - son superbloc primaire se relit tel qu'écrit : c'est lui que tout
    ///   montage prendra. Le moteur l'adopte (avec les clés neuves : un
    ///   reverrouillage attend alors la phrase neuve, comme un
    ///   redémarrage), récrit le miroir et vide. Confirmé, l'opération
    ///   est faite, et l'effacement tenté ; sinon [`Error::Unsettled`] ;
    /// - le primaire ne se relit pas, ou autre qu'écrit, ou bien le
    ///   miroir porte seul cette génération (le disque a perdu le
    ///   primaire : le montage prendrait le miroir) : [`Error::Unsettled`]
    ///   aussi, et rien n'est recopié.
    ///
    /// Dans les trois cas le moteur reste en lecture seule, comme après
    /// tout refus du périphérique ; un refus sans rapport avec lui (place,
    /// quota) le laisse en écriture.
    fn conclude(&mut self, r: Result<(), Error>, old: &Pointer) -> Result<Old, Error> {
        let posed = self.posed.take().unwrap_or_default();
        let Err(e) = r else {
            return Ok(self.retire(old, &posed.runs));
        };
        match self.landed(posed.sb) {
            Landed::No => {
                self.forget_table(&posed);
                self.discard()?;
                Err(e)
            }
            Landed::Unknown => {
                let _ = self.discard();
                Err(Error::Unsettled)
            }
            Landed::Yes(sb) => {
                self.fs.sb = sb;
                self.read_only = true;
                // Les domaines de la génération adoptée ; illisibles, plus
                // rien ne s'écrira de toute façon.
                let _ = self.discard();
                self.settle().map_err(|_| Error::Unsettled)?;
                Ok(self.erase_freed(old, &posed.runs))
            }
        }
    }

    /// Met à zéro la table des clés neuve d'une validation qui a échoué
    /// **avant** d'écrire un superbloc : rien ne la désigne, et elle porte
    /// la clé maîtresse sous une phrase jamais adoptée (troisième
    /// relecture, p2). Un superbloc tenté, on n'y touche pas : il pourrait
    /// avoir tenu. Au mieux : un disque qui refuse encore la garde.
    fn forget_table(&mut self, posed: &Posed) {
        let (None, Some(at)) = (posed.sb, posed.table) else {
            return;
        };
        let dev = &mut self.fs.dev;
        if dev
            .write_block(at, &[0; BLOCK_SIZE])
            .and_then(|()| dev.flush())
            .is_err()
        {
            self.read_only = true;
        }
    }

    /// La validation qui vient d'échouer a-t-elle pourtant posé un de ses
    /// superblocs ? `written` est le primaire, écrit avant son miroir et
    /// avant le dernier vidage : relu à sa place, c'est lui que le montage
    /// suivant prendra — s'il a tenu jusque-là, ce que seul un vidage
    /// confirme. Le montage prend la plus haute génération de **toutes**
    /// les copies : « rien n'est posé » ne se dit qu'après avoir relu le
    /// miroir aussi (troisième relecture, P1).
    fn landed(&self, written: Option<Superblock>) -> Landed {
        // Refusée avant les superblocs : rien n'est posé.
        let Some(written) = written else {
            return Landed::No;
        };
        let primary = self.superblock_at(written.location());
        if primary == Ok(Some(written)) {
            return Landed::Yes(written);
        }
        let mirror = Superblock {
            mirror: true,
            ..written
        };
        let absent = |copy: Result<Option<Superblock>, Error>| {
            copy.is_ok_and(|sb| sb.is_none_or(|sb| sb.generation != written.generation))
        };
        if absent(primary) && absent(self.superblock_at(mirror.location())) {
            Landed::No
        } else {
            Landed::Unknown
        }
    }

    /// Le superbloc valide du bloc `at`, relu ; `None` : aucun.
    fn superblock_at(&self, at: u64) -> Result<Option<Superblock>, Error> {
        let mut block = [0; BLOCK_SIZE];
        self.fs
            .dev
            .read_block(at, &mut block)
            .map_err(|_| Error::Io)?;
        Ok(Superblock::decode(&block, at, self.fs.dev.block_count()).ok())
    }

    /// Rend sûre la génération montée, qui peut n'être que dans le cache du
    /// périphérique : récrit l'**autre** copie de son superbloc (jamais
    /// celle qui vient d'être lue, qu'une coupure pourrait déchirer), et
    /// vide. Rien de la génération d'avant ne s'efface sans cela.
    fn settle(&mut self) -> Result<(), Error> {
        let copy = Superblock {
            mirror: !self.fs.sb.mirror,
            ..self.fs.sb
        };
        let block = copy.encode()?;
        let dev = &mut self.fs.dev;
        dev.write_block(copy.location(), &block)
            .and_then(|()| dev.flush())
            .map_err(|_| Error::Io)
    }

    /// Après une opération de clés validée (constat A6) : ce que la
    /// génération d'avant tenait sous les anciens secrets est mis à zéro
    /// ([`FsWriter::erase_freed`]), puis une génération de plus remplace le
    /// superbloc d'avant ([`FsWriter::supersede`]).
    fn retire(&mut self, old: &Pointer, runs: &[(u64, u64)]) -> Old {
        let erased = self.erase_freed(old, runs);
        if erased == Old::Erased {
            self.supersede();
        }
        erased
    }

    /// Valide une génération de plus, sans rien changer d'autre que le
    /// superbloc : elle remplace celui de la génération d'avant, qui
    /// désignait la table des clés effacée. La table courante n'est **pas**
    /// récrite : une seconde copie resterait, libre, que l'opération de
    /// clés suivante ne saurait pas effacer (seconde relecture de la
    /// 0.22.0, N1). Refusée, le superbloc d'avant ne désigne plus que des
    /// zéros, et le moteur passe en lecture seule.
    fn supersede(&mut self) {
        if self.commit().is_err() {
            self.read_only = true;
            let _ = self.discard();
        }
    }

    /// Efface la table des clés d'avant (`old`) et les plages `runs` que
    /// la validation a libérées ([`FsWriter::erase`]).
    fn erase_freed(&mut self, old: &Pointer, runs: &[(u64, u64)]) -> Old {
        // La table d'avant n'est effacée que si la validation l'a bien
        // libérée : jamais un bloc que la génération montée tient.
        let freed = runs
            .iter()
            .any(|&(start, n)| start <= old.block && old.block < start.saturating_add(n));
        if !freed {
            self.read_only = true;
            return Old::Left;
        }
        self.erase(&[old.block], runs)
    }

    /// Met à zéro les tables des clés `tables` **d'abord**, vidées
    /// aussitôt, puis les plages `runs`, et vide. La génération montée doit
    /// être sûre (vidage confirmé) ; son superbloc est relu et comparé
    /// avant le premier effacement. [`Old::Erased`] seulement si le
    /// périphérique a tout accepté ; sinon le moteur passe en lecture seule
    /// et ce qui reste sera repris au montage suivant
    /// ([`FsWriter::old_keys`]).
    ///
    /// Ne vaut que pour les blocs que l'hôte peut réécrire : une mémoire
    /// flash peut garder ailleurs d'anciennes copies.
    fn erase(&mut self, tables: &[u64], runs: &[(u64, u64)]) -> Old {
        let sb = self.fs.sb;
        let held = self.superblock_at(sb.location()) == Ok(Some(sb));
        let dev = &mut self.fs.dev;
        let done = held
            && (|| {
                for &at in tables {
                    dev.write_block(at, &[0; BLOCK_SIZE])?;
                }
                dev.flush()?;
                for &(start, n) in runs {
                    for at in start..start.saturating_add(n) {
                        dev.write_block(at, &[0; BLOCK_SIZE])?;
                    }
                }
                dev.flush()
            })()
            .is_ok();
        if !done {
            self.read_only = true;
            return Old::Left;
        }
        Old::Erased
    }

    /// Reprend au montage l'effacement qu'une opération de clés n'a pas
    /// fini (coupure, refus du périphérique : relecture de la 0.22.0,
    /// M1). Une autre copie de superbloc qui désigne une autre table des
    /// clés que la génération montée est une génération d'avant
    /// l'opération. Dans l'ordre : la génération montée est rendue sûre
    /// ([`FsWriter::settle`] : après un redémarrage à chaud elle peut
    /// n'être que dans le cache, et effacer l'ancienne table avant elle
    /// laisserait, courant coupé, un volume qu'aucun secret n'ouvre —
    /// seconde relecture, N2), l'ancienne table est mise à zéro, puis une
    /// génération de plus remplace ce superbloc. Rien à faire quand la
    /// table est la même (l'état ordinaire) ou que l'autre ne se décode
    /// plus (déjà effacée).
    ///
    /// Une lecture refusée laisse un doute : [`Old::Left`], sans passer en
    /// lecture seule — un bloc mort de la génération d'avant n'arrête pas
    /// un volume sain (seconde relecture, n1). De même si la table montée
    /// est abîmée : rien ne se déverrouillera, et rien ne dit ce qui reste
    /// de l'ancienne (troisième relecture, p3).
    pub(crate) fn finish_keys(&mut self) -> Option<Old> {
        match self.fs.key_table() {
            Ok(Some(_)) => {}
            Ok(None) => return None,
            Err(_) => return Some(Old::Left),
        }
        let (stale, doubt) = self.stale_tables();
        if stale.is_empty() {
            return doubt.then_some(Old::Left);
        }
        if self.read_only {
            return Some(Old::Left);
        }
        if self.settle().is_err() {
            self.read_only = true;
            return Some(Old::Left);
        }
        if self.erase(&stale, &[]) == Old::Left {
            return Some(Old::Left);
        }
        if doubt {
            // Les superblocs d'avant restent : le montage suivant y
            // relira ce qui ne s'est pas lu, si rien ne les a remplacés.
            return Some(Old::Left);
        }
        self.supersede();
        Some(Old::Erased)
    }

    /// Les blocs des tables des clés que d'autres copies de superbloc
    /// désignent encore, autres que celle de la génération montée ; et si
    /// une lecture refusée laisse un doute.
    fn stale_tables(&self) -> (Vec<u64>, bool) {
        let budget = &mut Budget::new(64);
        let Ok(current) = self.fs.node_pointer_any(OBJ_KEYS, budget) else {
            return (Vec::new(), true);
        };
        let mut places = positions(self.fs.dev.block_count()).to_vec();
        places.extend(positions(self.fs.sb.total_blocks));
        places.sort_unstable();
        places.dedup();
        let (mut out, mut doubt) = (Vec::new(), false);
        for at in places {
            match self.stale_table(at, current.block) {
                Ok(Some(block)) if !out.contains(&block) => out.push(block),
                Ok(_) => {}
                Err(()) => doubt = true,
            }
        }
        (out, doubt)
    }

    /// La table des clés que le superbloc du bloc `at` désigne, s'il est
    /// d'une génération d'avant et qu'elle n'est pas `current` ; `Err` si
    /// une lecture a été refusée.
    fn stale_table(&self, at: u64, current: u64) -> Result<Option<u64>, ()> {
        // Refusée, une lecture laisse un doute ; tout autre échec dit que
        // ce qui était là n'y est plus.
        fn read<T>(r: Result<T, Error>) -> Result<Option<T>, ()> {
            match r {
                Ok(v) => Ok(Some(v)),
                Err(Error::Io) => Err(()),
                Err(_) => Ok(None),
            }
        }
        let Some(sb) = read(self.superblock_at(at))?.flatten() else {
            return Ok(None);
        };
        if sb.generation >= self.fs.sb.generation || !sb.encrypted() {
            return Ok(None);
        }
        let before = Filesystem {
            dev: &self.fs.dev,
            sb,
            report: self.fs.report,
            keys: None,
        };
        let budget = &mut Budget::new(64);
        let Some(ptr) = read(before.node_pointer_any(OBJ_KEYS, budget))? else {
            return Ok(None);
        };
        // Un superbloc d'avant peut mentir : jamais un bloc que la
        // génération montée tient.
        if ptr.block == current || !read(self.is_free(ptr.block))?.unwrap_or(false) {
            return Ok(None);
        }
        // Le bloc désigné doit porter le nœud de l'objet 4, somme juste,
        // et une table qui se décode ; illisible, il est effacé sans être
        // lu, puisqu'il est libre.
        Ok(match before.node_at(&ptr, OBJ_KEYS, budget) {
            Ok(node) => match &node.content {
                NodeContent::Inline(bytes) => KeyTable::decode(bytes).is_ok(),
                _ => false,
            },
            Err(Error::Io) => true,
            Err(_) => false,
        }
        .then_some(ptr.block))
    }

    /// Le bloc `at` est-il libre dans la génération montée ?
    fn is_free(&self, at: u64) -> Result<bool, Error> {
        let bits = self.fs.map_leaf(at / BITMAP_BITS, &mut Budget::new(64))?;
        Ok(at < self.fs.sb.total_blocks && bits.is_none_or(|b| !bitmap_get(&b, at % BITMAP_BITS)))
    }

    /// Relit en clair chaque fichier chiffré sous les anciennes clés, passe
    /// les domaines à `version`, prend les clés neuves, écrit la table et
    /// valide.
    fn rekey(&mut self, version: u32, vmk: Key32, table: &KeyTable) -> Result<(), Error> {
        let budget = &mut Budget::new(u64::MAX);
        // Les noms des dossiers chiffrés sortent en clair sous les anciennes
        // clés, puis se rescellent sous les neuves (hachages compris).
        let mut names: Vec<(u64, Vec<DirEntry>)> = Vec::new();
        self.atomically(|w| {
            for id in FIRST_USER_OBJECT..w.next_object {
                let node = match w.fs.node_any(id, budget) {
                    Ok(n) => n,
                    Err(Error::NotFound) => continue,
                    Err(e) => return Err(e),
                };
                match (node.object_nonce, node.kind) {
                    (None, _) => {}
                    (Some(_), ObjectKind::Directory) => {
                        names.push((id, w.unseal_names(id, budget)?))
                    }
                    (Some(_), _) => w.edit(id, Class::Grow, budget, unseal_all)?,
                }
            }
            Ok(())
        })?;
        for (i, d) in self.domains.iter_mut().enumerate() {
            if d.encrypted() {
                d.key_version = version;
                self.dirty_domains.insert(i);
            }
        }
        let mut ring = Keyring::new(self.fs.sb.uuid, version, vmk);
        self.derive(&mut ring)?;
        self.fs.keys = Some(ring);
        self.atomically(|w| {
            for (dir, list) in &names {
                for e in list {
                    let stored = w.store_name(*dir, &e.name, e.object, e.kind, budget)?;
                    w.dir_set(*dir, &stored, Some((e.object, e.kind)), budget)?;
                }
            }
            Ok(())
        })?;
        self.put_table(table, false)?;
        self.sync().map(|_| ())
    }

    /// Retire du dossier `dir` toutes ses entrées et les rend, noms
    /// ouverts.
    fn unseal_names(&mut self, dir: u64, budget: &mut Budget) -> Result<Vec<DirEntry>, Error> {
        let names = self.dir_names(dir, budget)?.ok_or(Error::NotFound)?;
        let mut stored: Vec<DirEntry> = Vec::new();
        loop {
            let after = stored.last().map(|e| e.name.clone()).unwrap_or_default();
            let page = self.list_from(dir, &after, false, crate::MAX_LIST, budget)?;
            if page.is_empty() {
                break;
            }
            stored.extend(page);
        }
        let mut out = Vec::with_capacity(stored.len());
        for e in stored {
            let name = names.open(&e.name, e.object, e.kind)?;
            self.dir_set(dir, &e.name, None, budget)?;
            out.push(DirEntry { name, ..e });
        }
        Ok(out)
    }

    /// Table neuve : la phrase en 0, la clé de secours en 1.
    fn fresh_table(
        &mut self,
        version: u32,
        vmk: &Key32,
        phrase: &[u8],
        recovery: &[u8; RECOVERY_KEY_LEN],
    ) -> Result<KeyTable, Error> {
        let uuid = self.fs.sb.uuid;
        let rng = self.rng.as_mut().ok_or(Error::NoEntropy)?;
        table_for(&uuid, version, vmk, phrase, recovery, rng)
    }

    /// Écrit `table` dans l'objet 4, créé d'abord si `create`.
    fn put_table(&mut self, table: &KeyTable, create: bool) -> Result<(), Error> {
        let bytes = table.encode()?;
        self.atomically(|w| {
            if create {
                w.new_key_object()?;
            }
            w.file_set(OBJ_KEYS, None, Some((0, &bytes)), &mut Budget::new(64))
        })
    }

    /// Crée la table des clés (objet 4), vide, dans le domaine système.
    fn new_key_object(&mut self) -> Result<(), Error> {
        let node = ObjectNode {
            id: OBJ_KEYS,
            generation: 0,
            kind: ObjectKind::KeyTable,
            domain: 0,
            size: 0,
            created: self.clock,
            modified: self.clock,
            parent: 0,
            blocks: 1,
            dated: true,
            object_nonce: None,
            content: NodeContent::Inline(Vec::new()),
        };
        self.log(OBJ_KEYS);
        self.dirty.insert(
            OBJ_KEYS,
            Obj {
                node,
                old: None,
                removed: false,
                body: Body::File(FileBody::default()),
                dead: Vec::new(),
            },
        );
        self.admit(OBJ_KEYS, Counts::default(), Class::Grow)
    }

    /// Les opérations sur les clés valident seules : rien ne doit attendre.
    fn quiet(&self) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if self.pending() {
            return Err(Error::NotEmpty);
        }
        Ok(())
    }
}

/// Pose `slot` à l'indice `index` de `table`.
fn put_slot(table: &mut KeyTable, index: usize, slot: KeySlot) {
    if let Some(s) = table.slots.get_mut(index) {
        *s = Some(slot);
    }
}

/// L'emplacement de phrase que `phrase` ouvre : son indice, la version et
/// la clé maîtresse.
fn phrase_slot(
    uuid: &[u8; 16],
    table: &KeyTable,
    phrase: &[u8],
) -> Result<(usize, u32, Key32), Error> {
    for (i, slot) in table.slots.iter().enumerate() {
        let Some(s) = slot else { continue };
        if !matches!(s.kind, SlotKind::Passphrase { .. }) {
            continue;
        }
        let mut one = KeyTable::default();
        put_slot(&mut one, i, *s);
        match unwrap(uuid, &one, Secret::Passphrase(phrase)) {
            Ok((version, vmk)) => return Ok((i, version, vmk)),
            Err(Error::BadSecret) => {}
            Err(e) => return Err(e),
        }
    }
    Err(Error::BadSecret)
}

/// Les secrets d'une activation, tous tirés avant d'écrire.
struct Fresh {
    vmk: Key32,
    /// Sur le tas, effacée à sa chute par Onyx.
    recovery: Key32,
    table: KeyTable,
}

impl Fresh {
    fn draw(uuid: &[u8; 16], phrase: &[u8], rng: &mut Rng) -> Result<Self, Error> {
        let vmk = new_vmk(rng)?;
        let recovery = Key32::random(rng).map_err(|_| Error::NoEntropy)?;
        let table = table_for(
            uuid,
            crypt::FIRST_KEY_VERSION,
            &vmk,
            phrase,
            recovery.expose(),
            rng,
        )?;
        Ok(Self {
            vmk,
            recovery,
            table,
        })
    }
}

/// Table neuve du volume `uuid` : la phrase en 0, la clé de secours en 1.
fn table_for(
    uuid: &[u8; 16],
    version: u32,
    vmk: &Key32,
    phrase: &[u8],
    recovery: &[u8; RECOVERY_KEY_LEN],
    rng: &mut Rng,
) -> Result<KeyTable, Error> {
    let mut table = KeyTable::default();
    let p = wrap(
        uuid,
        PHRASE_SLOT,
        version,
        vmk,
        Secret::Passphrase(phrase),
        rng,
    )?;
    let r = wrap(
        uuid,
        RECOVERY_SLOT,
        version,
        vmk,
        Secret::Recovery(recovery),
        rng,
    )?;
    put_slot(&mut table, PHRASE_SLOT, p);
    put_slot(&mut table, RECOVERY_SLOT, r);
    Ok(table)
}

/// Étapes du reformatage chiffré ([`FsWriter::reformat_encrypted_watched`]),
/// dans l'ordre ; chacune finie et vidée sur le périphérique. Ce qu'une
/// coupure laisse juste après chacune (le service le retrouve au
/// démarrage suivant) :
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Tout l'aléa tiré, Argon2id compris ; rien d'écrit : l'ancien
    /// volume, intact.
    Drawn,
    /// La marque d'effacement posée au bloc 0 (0.22.0), puis les
    /// superblocs de l'ancien volume effacés : partition à reformater
    /// (en clair, au démarrage suivant).
    SuperblocksWiped,
    /// Chaque bloc remis à zéro, la marque exceptée : partition à
    /// reformater.
    BlocksWiped,
    /// Volume neuf construit, en clair et vide (`KeyState::Clear`) ; la
    /// marque est ôtée.
    Built,
    /// Volume neuf chiffré et validé ; la réponse (la clé de secours)
    /// n'est pas encore rendue.
    Activated,
}

impl Activation {
    /// Toutes les étapes, dans l'ordre.
    pub const ALL: [Self; 5] = [
        Self::Drawn,
        Self::SuperblocksWiped,
        Self::BlocksWiped,
        Self::Built,
        Self::Activated,
    ];

    /// Nom court, pour un journal et pour désigner un point d'arrêt
    /// d'essai : `alea`, `superblocs`, `blocs`, `construit`, `active`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Drawn => "alea",
            Self::SuperblocksWiped => "superblocs",
            Self::BlocksWiped => "blocs",
            Self::Built => "construit",
            Self::Activated => "active",
        }
    }
}
