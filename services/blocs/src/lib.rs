//! Un disque servi par le protocole des blocs de Quartz
//! (`quartz_wire::block`), vu comme les secteurs d'`ardoise-disk`.
//!
//! Le protocole ne porte pas les données dans ses messages : le client
//! confie une fois au service une **fenêtre**, une mémoire à lui, que
//! chaque lecture remplit. Ici la fenêtre est le trait [`Window`] ; sur
//! Basalte, une mémoire que le service projette ; dans les essais, des
//! octets partagés avec un faux pilote.
//!
//! **Lecture seule, par construction.** [`ReadDisk`] ne réalise que
//! `Sectors` et n'émet que quatre demandes : décrire, confier la fenêtre,
//! lire, reprendre la fenêtre. Aucun chemin de cette crate n'émet « écrire »
//! ni « vider », même devant un service qui laisserait écrire : ce code
//! n'existe pas ici.
//!
//! Le service est tenu pour hostile par le client du protocole
//! (`quartz_wire::block::Client`), qui refuse toute réponse qui n'est pas
//! exactement celle attendue ; ici, tout refus est une erreur
//! d'entrée-sortie. Une seule exception : un service relancé a oublié la
//! fenêtre et le dit (état 3) ; elle lui est confiée de nouveau et la
//! lecture rejouée, une fois.
//!
//! `no_std`, sans `unsafe`.

#![no_std]

use core::cell::RefCell;

use ardoise_core::IoError;
use ardoise_disk::Sectors;
use quartz_wire::block::{Client, Error, Geometry, Link, STATUS_NO_WINDOW};

/// La mémoire confiée au service : il y dépose ce qu'il lit.
pub trait Window {
    /// La poignée de cette mémoire, jointe à la demande de la confier.
    fn handle(&self) -> u64;
    /// Sa taille en octets : des pages entières, de 4 Kio à 1 Mio.
    fn bytes(&self) -> u64;
    /// Copie dans `buf` les octets de la fenêtre à partir de `offset` ;
    /// faux si la plage en sort.
    fn copy_out(&self, offset: u64, buf: &mut [u8]) -> bool;
}

/// Pourquoi le disque ne s'ouvre pas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError<E> {
    /// Le service ne s'est pas décrit, ou mal.
    Describe(Error<E>),
    /// Le service n'a pas pris la fenêtre.
    Attach(Error<E>),
    /// La fenêtre ne loge pas un secteur du disque.
    Window,
}

/// Un disque qu'on ne sait que lire.
#[derive(Debug)]
pub struct ReadDisk<L, W> {
    /// Le point d'appel et l'état du client : `Sectors::read` prend
    /// `&self`, le protocole `&mut`.
    link: RefCell<(L, Client)>,
    window: W,
    geometry: Geometry,
    /// Secteurs par transfert, au plus : ce que loge la fenêtre.
    per_transfer: u64,
}

impl<L: Link, W: Window> ReadDisk<L, W> {
    /// Demande au service de décrire son disque, puis lui confie `window`.
    ///
    /// # Errors
    /// [`OpenError`].
    pub fn open(mut link: L, window: W) -> Result<Self, OpenError<L::Error>> {
        let mut client = Client::open(&mut link).map_err(OpenError::Describe)?;
        let geometry = client.geometry();
        let per_transfer = window
            .bytes()
            .checked_div(u64::from(geometry.block_bytes()))
            .unwrap_or(0);
        if per_transfer == 0 {
            return Err(OpenError::Window);
        }
        client
            .attach(&mut link, window.handle(), window.bytes())
            .map_err(OpenError::Attach)?;
        Ok(Self {
            link: RefCell::new((link, client)),
            window,
            geometry,
            per_transfer,
        })
    }

    /// Reprend la fenêtre au service et rend le point d'appel et la
    /// fenêtre. Un refus du service n'y change rien : la fenêtre est rendue.
    pub fn close(self) -> (L, W) {
        let (mut link, mut client) = self.link.into_inner();
        let _ = client.detach(&mut link);
        (link, self.window)
    }

    /// Les secteurs d'un transfert de `bytes` octets, s'il est entier.
    fn sectors_of(&self, bytes: usize) -> Option<u64> {
        let sector = u64::from(self.geometry.block_bytes());
        let bytes = u64::try_from(bytes).ok()?;
        (bytes != 0 && bytes.is_multiple_of(sector)).then(|| bytes.checked_div(sector))?
    }

    /// Octets d'un transfert : ce que loge la fenêtre, en secteurs entiers.
    fn chunk_bytes(&self) -> usize {
        let bytes = self
            .per_transfer
            .saturating_mul(u64::from(self.geometry.block_bytes()));
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }

    /// Lit `sectors` secteurs depuis `lba` au début de la fenêtre. Un
    /// service qui dit ne plus tenir la fenêtre la reçoit de nouveau, et
    /// la lecture est rejouée une fois.
    fn fill(&self, link: &mut L, client: &mut Client, lba: u64, sectors: u64) -> Option<u64> {
        match client.read(link, lba, sectors, 0) {
            Ok(span) => Some(u64::from(span.offset)),
            Err(Error::Refused(STATUS_NO_WINDOW)) => {
                client
                    .attach(link, self.window.handle(), self.window.bytes())
                    .ok()?;
                let span = client.read(link, lba, sectors, 0).ok()?;
                Some(u64::from(span.offset))
            }
            Err(_) => None,
        }
    }
}

impl<L: Link, W: Window> Sectors for ReadDisk<L, W> {
    fn sector_bytes(&self) -> u32 {
        self.geometry.block_bytes()
    }

    fn sectors(&self) -> u64 {
        self.geometry.blocks()
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), IoError> {
        self.sectors_of(buf.len()).ok_or(IoError)?;
        let mut at = lba;
        let mut guard = self.link.try_borrow_mut().map_err(|_| IoError)?;
        let (link, client) = &mut *guard;
        for chunk in buf.chunks_mut(self.chunk_bytes()) {
            let sectors = self.sectors_of(chunk.len()).ok_or(IoError)?;
            let offset = self.fill(link, client, at, sectors).ok_or(IoError)?;
            if !self.window.copy_out(offset, chunk) {
                return Err(IoError);
            }
            at = at.checked_add(sectors).ok_or(IoError)?;
        }
        Ok(())
    }
}
