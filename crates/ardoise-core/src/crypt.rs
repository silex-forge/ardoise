//! Chiffrement au repos (0.19.0, conception du 2026-12-22) : clés,
//! sceaux d'étendues et de données en ligne, emplacements de clé. Toute la
//! cryptographie vient d'Onyx.
//!
//! ```text
//! secret ──(Argon2id | HKDF)──▶ clé d'emplacement ──enveloppe──▶ clé maîtresse (VMK)
//! VMK ──HKDF « ardoise.domain-key.v1 » (UUID, domaine, utilisateur, application, version)──▶ clé de domaine
//! clé de domaine ──HKDF « ardoise.file-key.v1 » (nonce d'objet)──▶ clé du fichier
//! clé de domaine ──HKDF « ardoise.names-key.v1 » (nonce du dossier)──▶ clé des noms (0.21.0)
//! ```
//!
//! La clé maîtresse ne s'écrit qu'enveloppée ; les clés de domaine et de
//! fichier ne s'écrivent jamais. Chaque scellement tire un nonce de 24
//! octets de l'aléa et le range avec l'étiquette : rien ne dépend de ce
//! qu'une écriture ne se rejoue pas.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ardoise_format::{
    Domain, KeySlot, KeyTable, NAME_HASH_LEN, OBJECT_NONCE_LEN, ObjectKind, SEAL_LEN,
    SEAL_NONCE_LEN, SEAL_TAG_LEN, SLOT_SALT_LEN, Seal, SlotKind, WRAPPED_KEY_LEN, sealed_name_len,
    validate_name, validate_sealed_name,
};
use onyx_crypto::{
    CryptoError, Domain as Label, EntropySource, Generator, KdfParams, Key32, RandomError, aead,
    argon, hkdf_sha512,
};

use crate::Error;

const DOMAIN_KEY: Label = Label::new(b"ardoise.domain-key.v1");
const FILE_KEY: Label = Label::new(b"ardoise.file-key.v1");
const RECOVERY_KEY: Label = Label::new(b"ardoise.recovery-key.v1");
const EXTENT_AD: &[u8] = b"ardoise.extent.v1";
const INLINE_AD: &[u8] = b"ardoise.inline.v1";
const NAMES_KEY: Label = Label::new(b"ardoise.names-key.v1");
const BOUND_NAMES: Label = Label::new(b"ardoise.bound-names.v1");
const ACCOUNT_OWNER: Label = Label::new(b"ardoise.account-owner.v1");

/// Marque des versions de clé maîtresse d'un volume **aux comptes liés**
/// (0.21.8) : un volume activé depuis porte ce bit dans chaque version de
/// sa clé, rotations comprises. La version est dans les données associées
/// de chaque emplacement de la table des clés : seul qui tient la phrase
/// ou la clé de secours peut l'écrire, et la réécrire hors ligne empêche
/// d'ouvrir le volume. C'est ce qui dit, de façon authentifiée, qu'aucun
/// compte de ce volume n'est « d'avant » (propriétaire zéro).
pub const BOUND_KEY_VERSION: u32 = 1 << 31;

/// La version qui suit `old` à une rotation : les 31 bits bas comptent, la
/// marque reste ce qu'elle était. Un volume d'avant n'atteint donc jamais
/// la marque en comptant (il serait pris pour lié, et tous ses comptes
/// refusés), et un volume lié ne la perd pas (troisième relecture de la
/// 0.21.8, m3).
pub(crate) fn next_key_version(old: u32) -> Result<u32, Error> {
    let count = old & !BOUND_KEY_VERSION;
    if count >= !BOUND_KEY_VERSION {
        return Err(Error::TooLarge);
    }
    Ok((old & BOUND_KEY_VERSION) | count.saturating_add(1))
}

/// Première version de la clé maîtresse d'un volume activé.
pub(crate) const FIRST_KEY_VERSION: u32 = BOUND_KEY_VERSION | 1;
const NAME_HASH: Label = Label::new(b"ardoise.name-hash.v1");
const NAME_AD: &[u8] = b"ardoise.name.v1";
const SLOT_AD: &[u8] = b"ardoise.keyslot.v1";

/// Longueur d'une clé de secours.
pub const RECOVERY_KEY_LEN: usize = 32;

/// Paramètres d'Argon2id d'un emplacement de phrase neuf : le plancher
/// d'Onyx (64 Mio, 3 passes, une voie), ≈ 0,1 à 0,3 s sur la machine de
/// mesure ; `ardoised` doit pouvoir allouer 64 Mio pendant le calcul.
pub const PASSPHRASE_PARAMS: (u32, u32, u32) = (argon::M_KIB_MIN, argon::T_MIN, 1);

/// Source d'aléa de l'appelant (`ardoised` : l'instruction `rdrand` ;
/// essais : une source fixée), derrière le générateur d'Onyx.
pub(crate) struct Entropy(pub(crate) Box<dyn EntropySource>);

impl EntropySource for Entropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
        self.0.fill(out)
    }
}

impl core::fmt::Debug for Entropy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Entropy(…)")
    }
}

/// Générateur d'Onyx sur la source de l'appelant.
pub(crate) type Rng = Generator<Entropy>;

/// Fait le générateur ; [`Error::NoEntropy`] si la source refuse.
pub(crate) fn rng(source: Box<dyn EntropySource>) -> Result<Rng, Error> {
    Generator::new(Entropy(source)).map_err(|_| Error::NoEntropy)
}

/// Octets tirés de l'aléa.
pub(crate) fn draw<const N: usize>(rng: &mut Rng) -> Result<[u8; N], Error> {
    let mut out = [0u8; N];
    rng.fill(&mut out).map_err(|_| Error::NoEntropy)?;
    Ok(out)
}

/// Le secret présenté pour ouvrir un emplacement.
#[derive(Clone, Copy)]
pub enum Secret<'a> {
    /// Une phrase (jamais vide).
    Passphrase(&'a [u8]),
    /// La clé de secours.
    Recovery(&'a [u8; RECOVERY_KEY_LEN]),
}

impl core::fmt::Debug for Secret<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Passphrase(_) => "Passphrase(…)",
            Self::Recovery(_) => "Recovery(…)",
        })
    }
}

/// Les clés d'un volume déverrouillé : la clé maîtresse et sa version, et
/// les clés des domaines chiffrés, dérivées.
pub(crate) struct Keyring {
    uuid: [u8; 16],
    version: u32,
    vmk: Key32,
    domains: BTreeMap<u32, Key32>,
}

impl core::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "Keyring(version {}, {} domaines)",
            self.version,
            self.domains.len()
        )
    }
}

/// Erreur d'Onyx sur une dérivation qui ne peut pas échouer (matière non
/// vide, domaine non vide) : un bogue.
fn bug(_: CryptoError) -> Error {
    Error::Corrupted {
        block: 0,
        object: 0,
        reason: ardoise_format::FormatError::BadKeyTable,
    }
}

impl Keyring {
    /// Trousseau d'une clé maîtresse, sans domaine encore.
    pub(crate) fn new(uuid: [u8; 16], version: u32, vmk: Key32) -> Self {
        Self {
            uuid,
            version,
            vmk,
            domains: BTreeMap::new(),
        }
    }

    /// Version de la clé maîtresse.
    pub(crate) const fn version(&self) -> u32 {
        self.version
    }

    /// Dérive et retient la clé du domaine `index`.
    pub(crate) fn add_domain(&mut self, index: u32, d: &Domain) -> Result<(), Error> {
        let key = hkdf_sha512(
            &DOMAIN_KEY,
            &self.uuid,
            &[self.vmk.expose()],
            &[
                &index.to_le_bytes(),
                &d.user.to_le_bytes(),
                &d.application.to_le_bytes(),
                &self.version.to_le_bytes(),
            ],
        )
        .map_err(bug)?;
        self.domains.insert(index, key);
        Ok(())
    }

    /// Le trousseau tient-il la clé du domaine `index` (un domaine qui
    /// chiffre) ?
    pub(crate) fn has_domain(&self, index: u32) -> bool {
        self.domains.contains_key(&index)
    }

    /// Clé du fichier de nonce `nonce` dans le domaine `index` ;
    /// [`Error::Locked`] si le domaine n'a pas de clé.
    fn file_key(&self, index: u32, nonce: &[u8; OBJECT_NONCE_LEN]) -> Result<Key32, Error> {
        let domain = self.domains.get(&index).ok_or(Error::Locked)?;
        hkdf_sha512(&FILE_KEY, &self.uuid, &[domain.expose()], &[nonce]).map_err(bug)
    }

    /// Clé des noms du dossier `dir` (nonce `nonce`) du domaine `index` ;
    /// [`Error::Locked`] si le domaine n'a pas de clé.
    pub(crate) fn names(
        &self,
        index: u32,
        dir: u64,
        nonce: &[u8; OBJECT_NONCE_LEN],
    ) -> Result<NameKey, Error> {
        let domain = self.domains.get(&index).ok_or(Error::Locked)?;
        let key = hkdf_sha512(&NAMES_KEY, &self.uuid, &[domain.expose()], &[nonce]).map_err(bug)?;
        Ok(NameKey {
            key,
            uuid: self.uuid,
            domain: index,
            dir,
        })
    }

    /// Ce qui lie un contenu à sa place : volume, domaine, version de clé,
    /// objet, et la position du contenu dans l'objet.
    fn ad(&self, label: &[u8], index: u32, object: u64, at: u64, len: u64) -> Vec<u8> {
        let mut ad = Vec::with_capacity(label.len().saturating_add(48));
        ad.extend_from_slice(label);
        ad.extend_from_slice(&self.uuid);
        ad.extend_from_slice(&index.to_le_bytes());
        ad.extend_from_slice(&self.version.to_le_bytes());
        ad.extend_from_slice(&object.to_le_bytes());
        ad.extend_from_slice(&at.to_le_bytes());
        ad.extend_from_slice(&len.to_le_bytes());
        ad
    }
}

/// Ce qu'un sceau désigne : l'objet (domaine, identifiant, nonce) et la
/// place du contenu.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    pub(crate) domain: u32,
    pub(crate) object: u64,
    pub(crate) nonce: [u8; OBJECT_NONCE_LEN],
}

impl Place {
    /// Scelle sur place l'étendue `buf` (bloc logique `logical`).
    pub(crate) fn seal_extent(
        &self,
        keys: &Keyring,
        rng: &mut Rng,
        logical: u32,
        buf: &mut [u8],
    ) -> Result<Seal, Error> {
        let key = keys.file_key(self.domain, &self.nonce)?;
        let ad = keys.ad(
            EXTENT_AD,
            self.domain,
            self.object,
            logical.into(),
            buf.len() as u64,
        );
        seal(&key, rng, &ad, buf)
    }

    /// Ouvre sur place l'étendue `buf` ; [`Error::Integrity`] si elle ne
    /// s'authentifie pas (le tampon est alors nul).
    pub(crate) fn open_extent(
        &self,
        keys: &Keyring,
        seal: &Seal,
        logical: u32,
        buf: &mut [u8],
    ) -> Result<(), Error> {
        let key = keys.file_key(self.domain, &self.nonce)?;
        let ad = keys.ad(
            EXTENT_AD,
            self.domain,
            self.object,
            logical.into(),
            buf.len() as u64,
        );
        aead::open_detached(&key, &seal.nonce, &ad, buf, &seal.tag).map_err(|_| Error::Integrity {
            object: self.object,
        })
    }

    /// Données en ligne rangées : chiffré ‖ nonce ‖ étiquette.
    pub(crate) fn seal_inline(
        &self,
        keys: &Keyring,
        rng: &mut Rng,
        plain: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let key = keys.file_key(self.domain, &self.nonce)?;
        let ad = keys.ad(INLINE_AD, self.domain, self.object, 0, plain.len() as u64);
        let mut out = Vec::with_capacity(plain.len().saturating_add(SEAL_LEN));
        out.extend_from_slice(plain);
        let s = seal(&key, rng, &ad, &mut out)?;
        out.extend_from_slice(&s.nonce);
        out.extend_from_slice(&s.tag);
        Ok(out)
    }

    /// Le clair de données en ligne rangées.
    pub(crate) fn open_inline(&self, keys: &Keyring, stored: &[u8]) -> Result<Vec<u8>, Error> {
        let bad = Error::Integrity {
            object: self.object,
        };
        let len = stored.len().checked_sub(SEAL_LEN).ok_or(bad)?;
        let (body, rest) = stored.split_at(len);
        let (nonce, tag) = rest.split_at(SEAL_NONCE_LEN);
        let nonce: &[u8; SEAL_NONCE_LEN] = nonce.try_into().map_err(|_| bad)?;
        let tag: &[u8; SEAL_TAG_LEN] = tag.try_into().map_err(|_| bad)?;
        let key = keys.file_key(self.domain, &self.nonce)?;
        let ad = keys.ad(INLINE_AD, self.domain, self.object, 0, len as u64);
        let mut plain = body.to_vec();
        aead::open_detached(&key, nonce, &ad, &mut plain, tag).map_err(|_| bad)?;
        Ok(plain)
    }
}

fn seal(key: &Key32, rng: &mut Rng, ad: &[u8], buf: &mut [u8]) -> Result<Seal, Error> {
    let n = aead::Nonce::random(rng).map_err(|_| Error::NoEntropy)?;
    let nonce = *n.bytes();
    let tag = aead::seal_detached(key, n, ad, buf).map_err(|_| Error::TooLarge)?;
    Ok(Seal { nonce, tag })
}

/// Données associées d'un emplacement : volume, indice, et tout
/// l'emplacement hors de la clé enveloppée.
fn slot_ad(uuid: &[u8; 16], index: usize, slot: &KeySlot) -> Vec<u8> {
    let mut ad = Vec::with_capacity(SLOT_AD.len().saturating_add(81));
    ad.extend_from_slice(SLOT_AD);
    ad.extend_from_slice(uuid);
    ad.push(u8::try_from(index).unwrap_or(u8::MAX));
    ad.extend_from_slice(&slot.bound_bytes());
    ad
}

/// Clé d'emplacement tirée d'un secret, si le secret est du genre de
/// l'emplacement. Les paramètres d'Argon2id sont vérifiés par Onyx avant
/// tout calcul : un en-tête forgé ne fait rien allouer au-delà de ses
/// bornes.
fn slot_key(uuid: &[u8; 16], slot: &KeySlot, secret: Secret<'_>) -> Result<Option<Key32>, Error> {
    match (slot.kind, secret) {
        (SlotKind::Passphrase { m_kib, t, p }, Secret::Passphrase(phrase)) => {
            let params = KdfParams::new(m_kib, t, p).map_err(|_| Error::Corrupted {
                block: 0,
                object: ardoise_format::OBJ_KEYS,
                reason: ardoise_format::FormatError::BadKeyTable,
            })?;
            match argon::argon2id(&params, phrase, &slot.salt) {
                Ok(k) => Ok(Some(k)),
                Err(CryptoError::EmptyPassphrase) => Err(Error::BadSecret),
                Err(_) => Err(Error::MemoryLimit),
            }
        }
        (SlotKind::Recovery, Secret::Recovery(key)) => {
            hkdf_sha512(&RECOVERY_KEY, &slot.salt, &[key], &[uuid])
                .map(Some)
                .map_err(bug)
        }
        _ => Ok(None),
    }
}

/// Emplacement neuf qui enveloppe `vmk` (version `version`) sous `secret`,
/// à l'indice `index`.
pub(crate) fn wrap(
    uuid: &[u8; 16],
    index: usize,
    version: u32,
    vmk: &Key32,
    secret: Secret<'_>,
    rng: &mut Rng,
) -> Result<KeySlot, Error> {
    let kind = match secret {
        Secret::Passphrase([]) => return Err(Error::BadSecret),
        Secret::Passphrase(_) => {
            let (m_kib, t, p) = PASSPHRASE_PARAMS;
            SlotKind::Passphrase { m_kib, t, p }
        }
        Secret::Recovery(_) => SlotKind::Recovery,
    };
    let n = aead::Nonce::random(rng).map_err(|_| Error::NoEntropy)?;
    let mut slot = KeySlot {
        kind,
        version,
        salt: draw::<SLOT_SALT_LEN>(rng)?,
        nonce: *n.bytes(),
        wrapped: [0; WRAPPED_KEY_LEN],
    };
    let kek = slot_key(uuid, &slot, secret)?.ok_or(Error::BadSecret)?;
    let sealed = aead::seal(&kek, n, &slot_ad(uuid, index, &slot), vmk.expose())
        .map_err(|_| Error::TooLarge)?;
    slot.wrapped
        .copy_from_slice(sealed.get(..WRAPPED_KEY_LEN).ok_or(Error::TooLarge)?);
    Ok(slot)
}

/// La clé maîtresse et sa version, ouvertes par le premier emplacement que
/// `secret` ouvre ; [`Error::BadSecret`] si aucun.
pub(crate) fn unwrap(
    uuid: &[u8; 16],
    table: &KeyTable,
    secret: Secret<'_>,
) -> Result<(u32, Key32), Error> {
    for (index, slot) in table.slots.iter().enumerate() {
        let Some(slot) = slot else { continue };
        let Some(kek) = slot_key(uuid, slot, secret)? else {
            continue;
        };
        let Ok(vmk) = aead::open(
            &kek,
            &slot.nonce,
            &slot_ad(uuid, index, slot),
            &slot.wrapped,
        ) else {
            continue;
        };
        let mut bytes: [u8; 32] = vmk.expose().try_into().map_err(|_| Error::BadSecret)?;
        let key = Key32::from_bytes(bytes);
        // `from_bytes` a pris une copie : l'original, sur la pile, est la
        // clé maîtresse en clair (Onyx laisse son effacement à l'appelant).
        ardoise_proto::wipe(&mut bytes);
        return Ok((slot.version, key));
    }
    Err(Error::BadSecret)
}

/// Clé maîtresse neuve, tirée de l'aléa.
pub(crate) fn new_vmk(rng: &mut Rng) -> Result<Key32, Error> {
    Key32::random(rng).map_err(|_| Error::NoEntropy)
}

/// Nonce d'objet neuf, jamais nul.
pub(crate) fn object_nonce(rng: &mut Rng) -> Result<[u8; OBJECT_NONCE_LEN], Error> {
    loop {
        let n = draw::<OBJECT_NONCE_LEN>(rng)?;
        if n != [0; OBJECT_NONCE_LEN] {
            return Ok(n);
        }
    }
}

/// Clé des noms d'un dossier chiffré (0.21.0). Un nom stocké est
/// `hachage (16) ‖ nonce (24) ‖ nom rempli de zéros à 32 octets près ‖
/// étiquette (16)` : le hachage à clé, en tête, garde la recherche par nom
/// en `O(log n)` sans dire le nom ; il dépend du dossier (sa clé vient du
/// nonce du dossier), deux dossiers ne montrent donc pas qu'ils tiennent un
/// même nom. Le nom est scellé sous un nonce tiré de l'aléa, et ses données
/// associées le lient à son volume, son domaine, son dossier, l'objet qu'il
/// désigne et son genre : une entrée copiée ailleurs, ou qui désignerait un
/// autre objet, ne s'ouvre pas.
pub(crate) struct NameKey {
    key: Key32,
    uuid: [u8; 16],
    domain: u32,
    dir: u64,
}

impl core::fmt::Debug for NameKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "NameKey(domaine {}, dossier {})", self.domain, self.dir)
    }
}

impl NameKey {
    /// Hachage à clé du nom clair `name`.
    pub(crate) fn hash(&self, name: &[u8]) -> Result<[u8; NAME_HASH_LEN], Error> {
        let full =
            hkdf_sha512(&NAME_HASH, &self.uuid, &[self.key.expose()], &[name]).map_err(bug)?;
        let mut out = [0u8; NAME_HASH_LEN];
        out.copy_from_slice(full.expose().get(..NAME_HASH_LEN).ok_or(Error::TooLarge)?);
        Ok(out)
    }

    fn ad(&self, object: u64, kind: ObjectKind, hash: &[u8]) -> Vec<u8> {
        let mut ad = Vec::with_capacity(NAME_AD.len().saturating_add(48));
        ad.extend_from_slice(NAME_AD);
        ad.extend_from_slice(&self.uuid);
        ad.extend_from_slice(&self.domain.to_le_bytes());
        ad.extend_from_slice(&self.dir.to_le_bytes());
        ad.extend_from_slice(&object.to_le_bytes());
        ad.push(kind as u8);
        ad.extend_from_slice(hash);
        ad
    }

    /// Le nom stocké du nom clair `name` (valide) qui désigne `object`, de
    /// genre `kind`.
    pub(crate) fn seal(
        &self,
        rng: &mut Rng,
        name: &[u8],
        object: u64,
        kind: ObjectKind,
    ) -> Result<Vec<u8>, Error> {
        validate_name(name).map_err(|_| Error::InvalidName)?;
        let hash = self.hash(name)?;
        let mut body = name.to_vec();
        body.resize(
            sealed_name_len(name.len()).saturating_sub(NAME_HASH_LEN + SEAL_LEN),
            0,
        );
        let s = seal(&self.key, rng, &self.ad(object, kind, &hash), &mut body)?;
        let mut out = Vec::with_capacity(sealed_name_len(name.len()));
        out.extend_from_slice(&hash);
        out.extend_from_slice(&s.nonce);
        out.extend_from_slice(&body);
        out.extend_from_slice(&s.tag);
        Ok(out)
    }

    /// Le nom clair d'un nom stocké qui désigne `object` (genre `kind`) ;
    /// [`Error::Integrity`] s'il ne s'authentifie pas, n'a pas la forme
    /// d'un nom chiffré, ou ne donne pas un nom valide de ce hachage.
    pub(crate) fn open(
        &self,
        stored: &[u8],
        object: u64,
        kind: ObjectKind,
    ) -> Result<Vec<u8>, Error> {
        let bad = Error::Integrity { object: self.dir };
        validate_sealed_name(stored).map_err(|_| bad)?;
        let (hash, rest) = stored.split_at(NAME_HASH_LEN);
        let (nonce, rest) = rest.split_at(SEAL_NONCE_LEN);
        let (body, tag) = rest.split_at(rest.len().saturating_sub(SEAL_TAG_LEN));
        let nonce: &[u8; SEAL_NONCE_LEN] = nonce.try_into().map_err(|_| bad)?;
        let tag: &[u8; SEAL_TAG_LEN] = tag.try_into().map_err(|_| bad)?;
        let mut plain = body.to_vec();
        aead::open_detached(
            &self.key,
            nonce,
            &self.ad(object, kind, hash),
            &mut plain,
            tag,
        )
        .map_err(|_| bad)?;
        // Rempli de zéros : un nom n'en contient jamais.
        let len = plain
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |i| i.saturating_add(1));
        plain.truncate(len);
        // Le remplissage est le plus court possible, et le hachage est le
        // bon : sinon, un écrivain fautif.
        if validate_name(&plain).is_err()
            || sealed_name_len(plain.len()) != stored.len()
            || self.hash(&plain)? != *hash
        {
            return Err(bad);
        }
        Ok(plain)
    }
}

/// Le nonce d'un dossier **lié** à `label` (0.21.8) : fonction publique du
/// volume, du dossier et du nom de qui il sert. Sans secret : ce qui lie,
/// c'est que la clé des noms dérive de ce nonce — le changer rend tous
/// les noms du dossier illisibles.
pub(crate) fn bound_nonce(
    uuid: &[u8; 16],
    dir: u64,
    label: &[u8],
) -> Result<[u8; OBJECT_NONCE_LEN], Error> {
    if label.is_empty() {
        return Err(Error::InvalidName);
    }
    let key = hkdf_sha512(&BOUND_NAMES, uuid, &[label], &[&dir.to_le_bytes()]).map_err(bug)?;
    key.expose()
        .first_chunk::<OBJECT_NONCE_LEN>()
        .copied()
        .ok_or(Error::TooLarge)
}

/// Le propriétaire d'un compte, tel qu'il s'écrit dans le champ
/// `application` de son domaine (0.21.8) : tiré du **nom** de qui le
/// compte sert (le nom du client, ou `home` pour le compte commun), seule
/// identité qui ne change pas d'une version du système à l'autre — le rang
/// d'un client dans le manifeste, lui, bouge. Jamais zéro, qui dit « compte
/// d'avant, lié à personne ». Fonction publique : ce qui lie, c'est que le
/// champ entre dans la dérivation de la clé du domaine.
pub(crate) fn owner_id(uuid: &[u8; 16], name: &[u8]) -> Result<u64, Error> {
    if name.is_empty() {
        return Err(Error::InvalidName);
    }
    let key = hkdf_sha512(&ACCOUNT_OWNER, uuid, &[name], &[]).map_err(bug)?;
    let id = key
        .expose()
        .first_chunk::<8>()
        .map(|b| u64::from_le_bytes(*b))
        .ok_or(Error::TooLarge)?;
    Ok(id.max(1))
}

#[cfg(test)]
const OWNER_RESEAU: u64 = 0x3b8b_9b11_ab35_8a61;
#[cfg(test)]
const OWNER_HOME: u64 = 0x3988_e76e_98d8_aa08;
#[cfg(test)]
const NONCE_RESEAU: [u8; OBJECT_NONCE_LEN] = [
    55, 183, 147, 229, 19, 238, 128, 22, 115, 118, 181, 8, 5, 147, 248, 8,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Troisième relecture de la 0.21.8, m2 : ces deux valeurs s'écrivent
    /// sur le disque et entrent dans des clés. Les changer (étiquette,
    /// ordre des morceaux, boutisme, troncature) ferait refuser tous les
    /// comptes de tous les volumes : vecteurs fixes.
    #[test]
    fn owner_and_bound_nonce_have_fixed_vectors() {
        let uuid = *b"0123456789abcdef";
        assert_eq!(owner_id(&uuid, b"reseau").unwrap(), OWNER_RESEAU);
        assert_eq!(owner_id(&uuid, b"home").unwrap(), OWNER_HOME);
        assert_eq!(bound_nonce(&uuid, 42, b"reseau").unwrap(), NONCE_RESEAU);
        // Chaque entrée compte.
        assert_ne!(owner_id(&[0; 16], b"reseau").unwrap(), OWNER_RESEAU);
        assert_ne!(bound_nonce(&uuid, 43, b"reseau").unwrap(), NONCE_RESEAU);
        assert_ne!(bound_nonce(&uuid, 42, b"reglages").unwrap(), NONCE_RESEAU);
    }

    /// m3 : la rotation compte sur 31 bits et garde la marque.
    #[test]
    fn the_next_key_version_keeps_the_mark_and_never_reaches_it() {
        assert_eq!(next_key_version(1), Ok(2));
        assert_eq!(next_key_version(0x7FFF_FFFE), Ok(0x7FFF_FFFF));
        assert_eq!(next_key_version(0x7FFF_FFFF), Err(Error::TooLarge));
        assert_eq!(
            next_key_version(FIRST_KEY_VERSION),
            Ok(BOUND_KEY_VERSION | 2)
        );
        assert_eq!(next_key_version(0xFFFF_FFFE), Ok(0xFFFF_FFFF));
        assert_eq!(next_key_version(0xFFFF_FFFF), Err(Error::TooLarge));
    }
    use alloc::format;
    use ardoise_format::{CIPHER_XCHACHA20_POLY1305, DomainKind};

    /// SplitMix64 à graine fixée.
    struct Fixed(u64);

    impl EntropySource for Fixed {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), RandomError> {
            for chunk in out.chunks_mut(8) {
                self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                for (b, v) in chunk.iter_mut().zip(z.to_le_bytes()) {
                    *b = v;
                }
            }
            Ok(())
        }
    }

    const UUID: [u8; 16] = [5; 16];
    const RECOVERY: [u8; 32] = [0x42; 32];

    fn generator(seed: u64) -> Rng {
        rng(Box::new(Fixed(seed))).unwrap_or_else(|_| panic!("aléa"))
    }

    fn keyring(rng: &mut Rng) -> Keyring {
        let mut keys = Keyring::new(UUID, 1, new_vmk(rng).unwrap_or_else(|_| panic!("clé")));
        let d = Domain {
            limit: u64::MAX,
            usage: 0,
            user: 0,
            application: 0,
            kind: DomainKind::Config,
            objects_limit: u64::MAX,
            objects: 0,
            cipher: CIPHER_XCHACHA20_POLY1305,
            key_version: 1,
        };
        for index in [1, 2] {
            assert!(keys.add_domain(index, &d).is_ok());
        }
        keys
    }

    #[test]
    fn a_sealed_extent_opens_only_at_its_own_place() {
        let mut rng = generator(1);
        let keys = keyring(&mut rng);
        let place = Place {
            domain: 1,
            object: 20,
            nonce: [7; OBJECT_NONCE_LEN],
        };
        let plain = [0x5A_u8; 512];
        let mut buf = plain;
        let seal = place
            .seal_extent(&keys, &mut rng, 3, &mut buf)
            .unwrap_or_else(|_| panic!("scellement"));
        assert_ne!(buf, plain);
        let sealed = buf;
        let mut ok = sealed;
        assert!(place.open_extent(&keys, &seal, 3, &mut ok).is_ok());
        assert_eq!(ok, plain);
        // Greffée ailleurs : autre bloc logique, autre objet, autre nonce
        // d'objet, autre domaine, autre volume ; refusée, tampon nul.
        let elsewhere = [
            (place, 4),
            (
                Place {
                    object: 21,
                    ..place
                },
                3,
            ),
            (
                Place {
                    nonce: [8; OBJECT_NONCE_LEN],
                    ..place
                },
                3,
            ),
            (Place { domain: 2, ..place }, 3),
        ];
        for (other, logical) in elsewhere {
            let mut moved = sealed;
            assert_eq!(
                other.open_extent(&keys, &seal, logical, &mut moved),
                Err(Error::Integrity {
                    object: other.object
                })
            );
            assert_eq!(moved, [0; 512]);
        }
        let mut other_volume = keyring(&mut generator(1));
        other_volume.uuid = [6; 16];
        let mut moved = sealed;
        assert!(
            place
                .open_extent(&other_volume, &seal, 3, &mut moved)
                .is_err()
        );
        // Tronquée : la longueur est liée.
        let mut short = [0u8; 511];
        short.copy_from_slice(&sealed[..511]);
        assert!(place.open_extent(&keys, &seal, 3, &mut short).is_err());
        // Domaine sans clé : verrouillé, rien n'est tenté.
        let locked = Place { domain: 9, ..place };
        assert_eq!(
            locked.open_extent(&keys, &seal, 3, &mut sealed.clone()),
            Err(Error::Locked)
        );
    }

    /// Chaque bit d'une étendue scellée retourné, un à un : chiffré, nonce
    /// et étiquette (0.21.1, relecture §2 : l'essai sur disque ne voyait
    /// que la somme CRC). Refusée `Integrity`, tampon nul, sans panique.
    /// Sous Miri, un bit sur 97.
    #[test]
    fn every_flipped_bit_of_a_sealed_extent_is_refused() {
        let mut rng = generator(2);
        let keys = keyring(&mut rng);
        let place = Place {
            domain: 1,
            object: 20,
            nonce: [7; OBJECT_NONCE_LEN],
        };
        let mut sealed = [0x33_u8; 256];
        let seal = place
            .seal_extent(&keys, &mut rng, 0, &mut sealed)
            .unwrap_or_else(|_| panic!("scellement"));
        let step = if cfg!(miri) { 97 } else { 1 };
        let total = (sealed.len() + seal.nonce.len() + seal.tag.len()) * 8;
        for bit in (0..total).step_by(step) {
            let (mut buf, mut forged) = (sealed, seal);
            let (byte, mask) = (bit / 8, 1u8 << (bit % 8));
            let at = if byte < buf.len() {
                buf.get_mut(byte)
            } else if byte < buf.len() + forged.nonce.len() {
                forged.nonce.get_mut(byte - buf.len())
            } else {
                forged.tag.get_mut(byte - buf.len() - forged.nonce.len())
            };
            if let Some(b) = at {
                *b ^= mask;
            }
            assert_eq!(
                place.open_extent(&keys, &forged, 0, &mut buf),
                Err(Error::Integrity { object: 20 }),
                "bit {bit}"
            );
            assert_eq!(buf, [0; 256], "bit {bit}");
        }
    }

    #[test]
    fn sealed_inline_data_is_bound_to_its_object_and_length() {
        let mut rng = generator(2);
        let keys = keyring(&mut rng);
        let place = Place {
            domain: 1,
            object: 30,
            nonce: [9; OBJECT_NONCE_LEN],
        };
        let stored = place
            .seal_inline(&keys, &mut rng, b"maison:essai")
            .unwrap_or_else(|_| panic!("scellement"));
        assert_eq!(stored.len(), 12 + SEAL_LEN);
        assert_eq!(
            place.open_inline(&keys, &stored).ok().as_deref(),
            Some(&b"maison:essai"[..])
        );
        let other = Place {
            object: 31,
            ..place
        };
        assert!(other.open_inline(&keys, &stored).is_err());
        for cut in [0, 1, SEAL_LEN - 1, SEAL_LEN, stored.len() - 1] {
            assert!(place.open_inline(&keys, &stored[..cut]).is_err(), "{cut}");
        }
        // Deux scellements du même clair : deux nonces, deux chiffrés.
        let again = place
            .seal_inline(&keys, &mut rng, b"maison:essai")
            .unwrap_or_else(|_| panic!("scellement"));
        assert_ne!(again, stored);
    }

    #[test]
    fn a_key_slot_opens_only_at_its_own_index_and_volume() {
        let mut rng = generator(3);
        let vmk = new_vmk(&mut rng).unwrap_or_else(|_| panic!("clé"));
        let slot = wrap(&UUID, 1, 4, &vmk, Secret::Recovery(&RECOVERY), &mut rng)
            .unwrap_or_else(|_| panic!("enveloppe"));
        let mut table = KeyTable::default();
        table.slots[1] = Some(slot);
        let (version, opened) =
            unwrap(&UUID, &table, Secret::Recovery(&RECOVERY)).unwrap_or_else(|_| panic!("ouvert"));
        assert_eq!((version, opened.expose()), (4, vmk.expose()));
        // Une autre clé de secours, un autre volume, un autre indice, une
        // autre version : refusés.
        assert_eq!(
            unwrap(&UUID, &table, Secret::Recovery(&[0x43; 32])).err(),
            Some(Error::BadSecret)
        );
        assert_eq!(
            unwrap(&[6; 16], &table, Secret::Recovery(&RECOVERY)).err(),
            Some(Error::BadSecret)
        );
        let mut moved = KeyTable::default();
        moved.slots[2] = Some(slot);
        assert_eq!(
            unwrap(&UUID, &moved, Secret::Recovery(&RECOVERY)).err(),
            Some(Error::BadSecret)
        );
        let mut older = slot;
        older.version = 3;
        table.slots[1] = Some(older);
        assert_eq!(
            unwrap(&UUID, &table, Secret::Recovery(&RECOVERY)).err(),
            Some(Error::BadSecret)
        );
        // Une phrase n'ouvre pas un emplacement de clé de secours.
        table.slots[1] = Some(slot);
        assert_eq!(
            unwrap(&UUID, &table, Secret::Passphrase(b"phrase")).err(),
            Some(Error::BadSecret)
        );
    }

    #[test]
    fn forged_argon_parameters_are_refused_before_any_work() {
        let slot = |m_kib, t, p| KeySlot {
            kind: SlotKind::Passphrase { m_kib, t, p },
            version: 1,
            salt: [1; SLOT_SALT_LEN],
            nonce: [2; SEAL_NONCE_LEN],
            wrapped: [3; WRAPPED_KEY_LEN],
        };
        // Sous le plancher, ou bien au-delà de ce qu'Onyx admet : refusés
        // sans rien allouer (l'essai finit à l'instant, même sous Miri).
        for (m, t, p) in [
            (argon::M_KIB_MIN - 1, argon::T_MIN, 1),
            (argon::M_KIB_MIN, argon::T_MIN - 1, 1),
            (u32::MAX, argon::T_MIN, 1),
            (argon::M_KIB_MIN, u32::MAX, 1),
            (argon::M_KIB_MIN, argon::T_MIN, 0),
        ] {
            let mut table = KeyTable::default();
            table.slots[0] = Some(slot(m, t, p));
            assert!(
                matches!(
                    unwrap(&UUID, &table, Secret::Passphrase(b"phrase")),
                    Err(Error::Corrupted { .. })
                ),
                "{m} {t} {p}"
            );
        }
    }

    #[test]
    fn secrets_and_keys_never_show_in_debug_output() {
        let shown = format!("{:?}", Secret::Passphrase(b"phrase-temoin"));
        assert!(!shown.contains("temoin"), "{shown}");
        let shown = format!("{:?}", Secret::Recovery(&[0xA7; 32]));
        assert!(
            !shown.contains("167") && !shown.to_lowercase().contains("a7"),
            "{shown}"
        );
        let keys = keyring(&mut generator(4));
        let shown = format!("{keys:?}");
        assert!(
            !shown.contains(&format!("{:?}", keys.vmk.expose())),
            "{shown}"
        );
    }

    /// Noms chiffrés (0.21.0), sans Argon2id : sous Miri aussi.
    #[test]
    fn a_sealed_name_opens_only_for_its_dir_object_and_kind() {
        let mut rng = generator(3);
        let keys = keyring(&mut rng);
        let names = |domain, dir, n| keys.names(domain, dir, &[n; OBJECT_NONCE_LEN]);
        let k = names(1, 30, 9).unwrap_or_else(|_| panic!("clé"));
        for name in [
            &b"a"[..],
            b"fichier.txt",
            &[b'z'; 32],
            &[b'y'; 33],
            &[b'x'; 255],
        ] {
            let s = k
                .seal(&mut rng, name, 40, ObjectKind::File)
                .unwrap_or_else(|_| panic!("scellement"));
            assert_eq!(s.len(), sealed_name_len(name.len()));
            assert!(
                !s.windows(name.len().min(8))
                    .any(|w| w == &name[..name.len().min(8)])
            );
            assert_eq!(k.open(&s, 40, ObjectKind::File).ok().as_deref(), Some(name));
            // Un autre objet, un autre genre, un autre dossier, un autre
            // domaine : refusé.
            for (key, object, kind) in [(&k, 41, ObjectKind::File), (&k, 40, ObjectKind::Directory)]
            {
                assert!(matches!(
                    key.open(&s, object, kind),
                    Err(Error::Integrity { .. })
                ));
            }
            for other in [names(1, 31, 9), names(1, 30, 8), names(2, 30, 9)] {
                let other = other.unwrap_or_else(|_| panic!("clé"));
                assert!(matches!(
                    other.open(&s, 40, ObjectKind::File),
                    Err(Error::Integrity { .. })
                ));
            }
        }
        // Le même nom scellé deux fois : deux nonces, même hachage.
        let one = k
            .seal(&mut rng, b"n", 40, ObjectKind::File)
            .unwrap_or_default();
        let two = k
            .seal(&mut rng, b"n", 40, ObjectKind::File)
            .unwrap_or_default();
        assert_ne!(one, two);
        assert_eq!(one.get(..16), two.get(..16));
        // Deux dossiers ne montrent pas qu'ils tiennent le même nom.
        let other = names(1, 30, 10).unwrap_or_else(|_| panic!("clé"));
        assert_ne!(k.hash(b"n").ok(), other.hash(b"n").ok());
        // Verrouillé : pas de clé de noms.
        assert!(matches!(names(3, 30, 9), Err(Error::Locked)));
    }

    /// La limite, écrite : un nom scellé montre la tranche de 32 octets de
    /// sa longueur, pas davantage ; deux noms égaux ne se reconnaissent pas
    /// (nonce neuf à chaque scellement), sauf par leur hachage dans un
    /// même dossier.
    #[test]
    fn a_sealed_name_shows_only_its_length_bucket() {
        let mut rng = generator(5);
        let keys = keyring(&mut rng);
        let k = keys
            .names(1, 30, &[9; OBJECT_NONCE_LEN])
            .unwrap_or_else(|_| panic!("clé"));
        let len = |rng: &mut _, n: usize| {
            k.seal(rng, &alloc::vec![b'q'; n], 40, ObjectKind::File)
                .unwrap_or_else(|_| panic!("scellement"))
                .len()
        };
        for (lo, hi, stored) in [(1, 32, 88), (33, 64, 120), (225, 255, 312)] {
            assert_eq!((len(&mut rng, lo), len(&mut rng, hi)), (stored, stored));
        }
        let a = k.seal(&mut rng, b"meme", 40, ObjectKind::File);
        let b = k.seal(&mut rng, b"meme", 40, ObjectKind::File);
        let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
        assert_eq!(a.get(..16), b.get(..16), "même hachage dans le dossier");
        assert_ne!(a.get(16..), b.get(16..), "nonce et chiffré neufs");
    }

    #[test]
    fn a_forged_name_is_refused_without_panic() {
        let mut rng = generator(4);
        let keys = keyring(&mut rng);
        let k = keys
            .names(1, 30, &[9; OBJECT_NONCE_LEN])
            .unwrap_or_else(|_| panic!("clé"));
        let s = k
            .seal(&mut rng, b"secret", 40, ObjectKind::File)
            .unwrap_or_default();
        // Chaque bit retourné, un à un (sous Miri, un bit sur 61, toutes
        // les positions dans l'octet passant tour à tour).
        let step = if cfg!(miri) { 61 } else { 1 };
        for bit in (0..s.len() * 8).step_by(step) {
            let mut f = s.clone();
            if let Some(b) = f.get_mut(bit / 8) {
                *b ^= 1 << (bit % 8);
            }
            assert!(matches!(
                k.open(&f, 40, ObjectKind::File),
                Err(Error::Integrity { .. })
            ));
        }
        // Tronqué ou allongé : n'a plus la forme d'un nom chiffré.
        for len in [0, 87, s.len() - 1] {
            let f = s.get(..len).unwrap_or_default();
            assert!(matches!(
                k.open(f, 40, ObjectKind::File),
                Err(Error::Integrity { .. })
            ));
        }
        let mut long = s.clone();
        long.extend_from_slice(&[0; 32]);
        assert!(matches!(
            k.open(&long, 40, ObjectKind::File),
            Err(Error::Integrity { .. })
        ));
        // Un nom invalide ne se scelle pas.
        for bad in [&b""[..], b".", b"..", b"a/b", b"a\0"] {
            assert!(matches!(
                k.seal(&mut rng, bad, 40, ObjectKind::File),
                Err(Error::InvalidName)
            ));
        }
    }
}
