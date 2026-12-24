//! Administration des domaines de quota : créer, borner, garder la place
//! d'un domaine, y ranger un objet ; écrire la table des domaines.
//!
//! Sous-module du moteur d'écriture (il en lit les champs privés), à part
//! depuis 0.18.0 : c'est le compte, pas la copie sur écriture.

use ardoise_format::{DomainKind, check_domain};

use super::*;

impl<D: BlockDeviceMut> FsWriter<D> {
    /// Crée un domaine de quota vide ; rend son numéro.
    ///
    /// # Errors
    /// [`Error::TooLarge`] au-delà de 32 768 domaines ;
    /// [`Error::UnknownDomain`] pour un genre système ;
    /// [`Error::NoSpace`] si la table agrandie entamait le plancher des
    /// libérations.
    pub fn create_domain(
        &mut self,
        limit: u64,
        user: u64,
        application: u64,
        kind: DomainKind,
    ) -> Result<u32, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let index = self.domains.len();
        let d = Domain {
            limit,
            usage: 0,
            user,
            application,
            kind,
            objects_limit: u64::MAX,
            objects: 0,
            cipher: ardoise_format::CIPHER_NONE,
            key_version: 0,
        };
        if index as u64 >= MAX_DOMAINS {
            return Err(Error::TooLarge);
        }
        check_domain(index, &d).map_err(|_| Error::UnknownDomain)?;
        self.domains.push(d);
        // Une table des domaines plus grande renchérit toute libération :
        // le plancher doit rester libre.
        let sb = &self.fs.sb;
        let need = sb.used_blocks.saturating_add(self.gross);
        if need.saturating_add(self.floor_blocks()) > sb.total_blocks {
            self.domains.pop();
            return Err(Error::NoSpace);
        }
        self.dirty_domains.insert(index);
        u32::try_from(index).map_err(|_| Error::TooLarge)
    }

    /// Change la limite d'un domaine (jamais celle du domaine système).
    ///
    /// # Errors
    /// [`Error::QuotaExceeded`] si l'usage la dépasse déjà.
    pub fn set_limit(&mut self, domain: u32, limit: u64) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let d = usize::try_from(domain).map_err(|_| Error::UnknownDomain)?;
        let dom = self
            .domains
            .get_mut(d)
            .filter(|_| d != 0)
            .ok_or(Error::UnknownDomain)?;
        if dom.usage > limit {
            return Err(Error::QuotaExceeded);
        }
        dom.limit = limit;
        self.dirty_domains.insert(d);
        Ok(())
    }

    /// Change la limite d'objets (fichiers et dossiers) d'un domaine
    /// (jamais du domaine système, qui ne les compte pas).
    ///
    /// # Errors
    /// [`Error::QuotaExceeded`] si le domaine en compte déjà plus.
    pub fn set_object_limit(&mut self, domain: u32, limit: u64) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let d = usize::try_from(domain).map_err(|_| Error::UnknownDomain)?;
        let dom = self
            .domains
            .get_mut(d)
            .filter(|_| d != 0)
            .ok_or(Error::UnknownDomain)?;
        if dom.objects > limit {
            return Err(Error::QuotaExceeded);
        }
        dom.objects_limit = limit;
        self.dirty_domains.insert(d);
        Ok(())
    }

    /// Garde la place du domaine `domain` (jamais le domaine système) :
    /// tant que le volume est monté, ce qui grandit dans un **autre**
    /// domaine que le système laisse libres, en plus de la réserve, deux
    /// fois la limite de `domain` — de quoi y récrire tout ce qu'il tient
    /// et grandir jusqu'à sa limite en une validation. Pas écrit sur le
    /// volume : à redire à chaque montage.
    ///
    /// # Errors
    /// [`Error::UnknownDomain`].
    pub fn guard(&mut self, domain: u32) -> Result<(), Error> {
        let d = usize::try_from(domain).map_err(|_| Error::UnknownDomain)?;
        if d == 0 || d >= self.domains.len() {
            return Err(Error::UnknownDomain);
        }
        self.guarded.insert(domain);
        Ok(())
    }

    /// Blocs qu'une écriture dans le domaine `domain` peut encore prendre
    /// avant [`Error::NoSpace`], écritures en attente comprises : le libre
    /// du volume moins ce que le domaine doit laisser (plancher des
    /// libérations ; hors du système, la réserve et la place gardée des
    /// autres domaines). Les métadonnées qu'ajoute l'écriture en prennent
    /// leur part. 0 en lecture seule. Le quota du domaine est à part
    /// ([`FsWriter::domains`]).
    pub fn available_blocks(&self, domain: u32) -> u64 {
        if self.read_only {
            return 0;
        }
        let sb = &self.fs.sb;
        let kept = if domain == 0 {
            self.floor_blocks()
        } else {
            self.floor_blocks()
                .max(sb.reserved_blocks)
                .saturating_add(self.guarded_for(domain))
        };
        sb.total_blocks
            .saturating_sub(kept)
            .saturating_sub(sb.used_blocks.saturating_add(self.gross))
    }

    /// Blocs libres que le domaine `domain` doit laisser aux domaines
    /// gardés ([`FsWriter::guard`]) ; 0 pour le domaine système.
    pub fn guarded_blocks(&self, domain: u32) -> u64 {
        if domain == 0 {
            0
        } else {
            self.guarded_for(domain)
        }
    }

    /// Range un fichier ou un dossier **vide** dans le domaine `domain` :
    /// ce qui y sera créé ensuite en hérite.
    ///
    /// # Errors
    /// [`Error::NotEmpty`], [`Error::UnknownDomain`],
    /// [`Error::QuotaExceeded`].
    pub fn set_domain(&mut self, id: u64, domain: u32, budget: &mut Budget) -> Result<(), Error> {
        self.redomain(id, domain, false, budget)
    }

    /// Range l'objet `id` dans le domaine `domain`, qu'il soit vide ou non :
    /// son nœud seul change, ce qu'il contient garde son domaine. Sert à
    /// reprendre un volume existant, objet par objet, des feuilles vers la
    /// racine ; chaque appel est atomique, et les comptes justes après
    /// chacun.
    ///
    /// # Errors
    /// [`Error::UnknownDomain`], [`Error::QuotaExceeded`]…
    pub fn move_to_domain(
        &mut self,
        id: u64,
        domain: u32,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        self.redomain(id, domain, true, budget)
    }

    fn redomain(
        &mut self,
        id: u64,
        domain: u32,
        filled: bool,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        if id < ardoise_format::FIRST_USER_OBJECT {
            return Err(Error::NotFound);
        }
        // Déjà rangé : rien à récrire.
        if self.stat(id, budget)?.domain == domain {
            return Ok(());
        }
        // Ce que tient un dossier aux noms scellés reste dans son domaine
        // (constat A1 de l'audit du 2026-12-24) : la lecture exige d'un
        // tel enfant le domaine de son dossier.
        let parent = self.stat(id, budget)?.parent;
        if self.seat(parent, budget)?.sealed {
            return Err(Error::CrossDomain);
        }
        self.atomically(|w| {
            let o = w.obj_mut(id, budget)?;
            if !filled && o.node.kind == ObjectKind::Directory && o.node.size != 0 {
                return Err(Error::NotEmpty);
            }
            // Un fichier chiffré est lié à la clé de son domaine (0.19.0).
            let file = o.node.kind == ObjectKind::File;
            let dir = o.node.kind == ObjectKind::Directory;
            let (old, empty) = (o.node.domain, o.node.size == 0);
            let sealed = o.node.object_nonce.is_some();
            if file && (w.encrypted_domain(old) || w.encrypted_domain(domain)) {
                return Err(Error::CrossDomain);
            }
            // Un dossier vide prend les noms de son domaine (chiffrés ou
            // non, 0.21.0) ; plein, il garde les siens, sauf s'ils sont
            // scellés : la clé de ses noms est celle de son domaine, il
            // n'en sort ni vers le clair ni vers un autre domaine chiffré
            // (relecture de la 0.21.7, M2 : ses noms devenaient illisibles).
            let nonce = match (dir, w.encrypted_domain(domain), sealed, empty) {
                (true, true, false, true) => Some(Some(w.fresh_nonce()?)),
                (true, false, true, true) => Some(None),
                (true, _, true, false) => return Err(Error::CrossDomain),
                _ => None,
            };
            let o = w.obj_mut(id, budget)?;
            if let Some(n) = nonce {
                o.node.object_nonce = n;
            }
            let (old, blocks) = (o.node.domain, measure(o).blocks);
            o.node.domain = domain;
            w.usage(old, blocks, 0)?;
            w.usage(domain, 0, blocks)?;
            w.count(old, false)?;
            w.count(domain, true)
        })
    }

    /// Écrit dans la table des domaines (objet 1) les enregistrements
    /// changés ; elle se compte elle-même dans le domaine système.
    pub(crate) fn flush_domains(&mut self) -> Result<(), Error> {
        if self.dirty_domains.is_empty() {
            return Ok(());
        }
        self.atomically(Self::write_domains)
    }

    fn write_domains(&mut self) -> Result<(), Error> {
        let budget = &mut Budget::new(u64::MAX);
        let size = (self.domains.len() as u64).saturating_mul(DOMAIN_SIZE as u64);
        // Le domaine 0 d'abord et en dernier : écrire la table change son
        // propre usage, qui ne bouge plus une fois ses granules réécrits.
        let mut todo: Vec<usize> = core::iter::once(0)
            .chain(self.dirty_domains.iter().copied())
            .collect();
        for _ in 0..4 {
            todo.push(0);
            for d in todo.drain(..) {
                let record = self.domains.get(d).ok_or(Error::UnknownDomain)?.encode();
                let at = (d as u64).saturating_mul(DOMAIN_SIZE as u64);
                self.file_set(OBJ_DOMAINS, Some(size), Some((at, &record)), budget)?;
            }
            let written = self.read_domain_zero(budget)?;
            if self.domains.first() == Some(&written) {
                return Ok(());
            }
        }
        Err(FormatError::UsageMismatch.into())
    }

    fn read_domain_zero(&self, budget: &mut Budget) -> Result<Domain, Error> {
        let mut record = [0u8; DOMAIN_SIZE];
        if let Some(Obj {
            node,
            body: Body::File(f),
            ..
        }) = self.dirty.get(&OBJ_DOMAINS)
        {
            read_exts(&self.fs, node, &f.exts, 0, &mut record, budget)?;
        }
        Ok(Domain::decode(&record)?)
    }
}
