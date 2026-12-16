//! Un disque de Quartz sur Basalte : le point d'appel du service de blocs
//! (`endpoint:disk`, le relais de lecture seule, pour `ext4d` ;
//! `endpoint:partition`, le relais d'écriture borné à la partition d'essai,
//! pour `ardoised`) et la mémoire que ce service remplit, ou lit.
//!
//! Crate à part d'`ardoise-rt` : ce qu'elle tire (`ardoise-blocs`, donc le
//! cœur d'Ardoise) veut un allocateur, que les témoins n'ont pas. Ses
//! copies dans la fenêtre sont, avec `ardoise-rt`, le code `unsafe` des
//! services.
#![no_std]

use core::cell::RefCell;

use ardoise_blocs::{Window, WindowMut};

use ardoise_rt::Buffer;
use basalte_sys::{
    ACCESS_READ, ACCESS_WRITE, Error, INIT_SELF, Rights, call, handle_close, handle_duplicate,
    memory_create, memory_map, message_info,
};
use quartz_wire::Words;
use quartz_wire::block::Link;

/// Taille d'une page.
const PAGE: u64 = 4096;

/// Le point d'appel vers le service de blocs.
pub struct DiskLink<'a> {
    /// Poignée d'appel (`endpoint:disk` ou `endpoint:partition` du
    /// manifeste).
    pub endpoint: u64,
    /// Tampon de messages du fil, partagé avec la boucle du service : il
    /// ne sert ici qu'à joindre la fenêtre.
    pub buffer: &'a RefCell<Buffer>,
}

impl Link for DiskLink<'_> {
    type Error = Error;

    fn call(&mut self, label: u32, words: Words, window: Option<u64>) -> Result<Words, Error> {
        let Some(window) = window else {
            return call(self.endpoint, message_info(0, 0, label, false), words)
                .map(|reply| reply.words);
        };
        // Un double à part : le message l'emporte, ce service garde sa
        // fenêtre.
        let granted = Rights::READ
            .union(Rights::WRITE)
            .union(Rights::MAP)
            .union(Rights::TRANSFER);
        let double = handle_duplicate(window, u64::from(granted.bits()), 0, 0)?;
        match self.buffer.try_borrow_mut() {
            Ok(mut buffer) => buffer.attach(double, granted),
            Err(_) => {
                let _ = handle_close(double);
                return Err(Error::InvalidArgument);
            }
        }
        let reply = call(self.endpoint, message_info(0, 1, label, false), words);
        if reply.is_err() {
            // Tout ou rien : le double n'est pas parti.
            let _ = handle_close(double);
        }
        reply.map(|reply| reply.words)
    }
}

/// La fenêtre : des pages à ce service, que le service de blocs projette
/// chez lui et remplit.
pub struct Memory {
    handle: u64,
    va: u64,
    bytes: u64,
}

impl Memory {
    /// `pages` pages neuves, projetées à `va`, adresse que l'appelant ne
    /// donne qu'ici.
    ///
    /// # Errors
    ///
    /// Le noyau refuse la mémoire ou sa projection.
    pub fn new(pages: u64, va: u64) -> Result<Self, Error> {
        let bytes = pages.checked_mul(PAGE).ok_or(Error::InvalidArgument)?;
        let handle = memory_create(pages)?;
        memory_map(
            u64::from(INIT_SELF),
            handle,
            va,
            0,
            pages,
            ACCESS_READ | ACCESS_WRITE,
        )?;
        Ok(Self { handle, va, bytes })
    }
}

impl Window for Memory {
    fn handle(&self) -> u64 {
        self.handle
    }

    fn bytes(&self) -> u64 {
        self.bytes
    }

    #[allow(unsafe_code)]
    fn copy_out(&self, offset: u64, buf: &mut [u8]) -> bool {
        let Ok(len) = u64::try_from(buf.len()) else {
            return false;
        };
        let Some(start) = offset
            .checked_add(len)
            .filter(|end| *end <= self.bytes)
            .and_then(|_| self.va.checked_add(offset))
            .and_then(|start| usize::try_from(start).ok())
        else {
            return false;
        };
        for (address, byte) in (start..).zip(buf.iter_mut()) {
            // SAFETY: l'octet est dans les pages projetées par `new` en
            // lecture pour la vie du processus ; aucune référence Rust ne
            // les vise, et une lecture volatile d'une mémoire qu'un autre
            // processus écrit rend un octet quelconque, jamais un état
            // invalide.
            *byte = unsafe { core::ptr::with_exposed_provenance::<u8>(address).read_volatile() };
        }
        true
    }
}

impl WindowMut for Memory {
    #[allow(unsafe_code)]
    fn copy_in(&self, offset: u64, data: &[u8]) -> bool {
        let Ok(len) = u64::try_from(data.len()) else {
            return false;
        };
        let Some(start) = offset
            .checked_add(len)
            .filter(|end| *end <= self.bytes)
            .and_then(|_| self.va.checked_add(offset))
            .and_then(|start| usize::try_from(start).ok())
        else {
            return false;
        };
        for (address, byte) in (start..).zip(data.iter()) {
            // SAFETY: l'octet est dans les pages projetées par `new` en
            // écriture pour la vie du processus ; aucune référence Rust ne
            // les vise. Le service de blocs ne les lit qu'à la demande
            // d'écrire qui suit.
            unsafe { core::ptr::with_exposed_provenance_mut::<u8>(address).write_volatile(*byte) };
        }
        true
    }
}
