//! Le faux service des essais : il parle le vrai format de fil, les
//! demandes passant par `quartz_wire::block::Server`, exactement comme chez
//! les relais de Quartz. Chaque message émis est consigné.

#![allow(dead_code, unreachable_pub)]

use std::cell::RefCell;
use std::rc::Rc;

use ardoise_blocs::{Window, WindowMut};
use quartz_wire::block::{Action, Geometry, Link, Server, done, status};
use quartz_wire::{Call, Words};

pub type Shared = Rc<RefCell<Vec<u8>>>;

/// Ce que les essais regardent du faux pilote après coup.
#[derive(Debug, Default)]
pub struct Seen {
    /// Chaque message émis par le client, dans l'ordre.
    pub sent: Vec<Words>,
    /// Le disque.
    pub disk: Vec<u8>,
    /// Vidages servis.
    pub flushes: u32,
}

/// Le faux service.
pub struct Pilot {
    pub server: Server,
    pub geometry: Geometry,
    pub writable: bool,
    pub sector: usize,
    /// La mémoire que le noyau projetterait pour cette poignée.
    pub memory: (u64, Shared),
    pub window: Option<Shared>,
    pub seen: Rc<RefCell<Seen>>,
    /// Réponse forcée à la prochaine demande, si le pilote ment.
    pub lie: Option<Words>,
}

pub const CALLER: u64 = 7;

impl Pilot {
    fn drive(&mut self, call: &Call, handle: Option<u64>) -> Words {
        match self.server.decide(call) {
            Action::Reply(words) => words,
            Action::Attach { slot, caller } => {
                if handle != Some(self.memory.0) {
                    return status(1);
                }
                let bytes = self.memory.1.borrow().len() as u64;
                let reply = self.server.attached(slot, caller, bytes);
                if reply[0] == 0 {
                    self.window = Some(Rc::clone(&self.memory.1));
                }
                reply
            }
            Action::Read { span, .. } => {
                let from = span.lba as usize * self.sector;
                let (at, len) = (span.offset as usize, span.bytes as usize);
                let window = self.window.as_ref().unwrap();
                window.borrow_mut()[at..at + len]
                    .copy_from_slice(&self.seen.borrow().disk[from..from + len]);
                done(true)
            }
            Action::Write { span, .. } => {
                let to = span.lba as usize * self.sector;
                let (at, len) = (span.offset as usize, span.bytes as usize);
                let window = self.window.as_ref().unwrap();
                self.seen.borrow_mut().disk[to..to + len]
                    .copy_from_slice(&window.borrow()[at..at + len]);
                done(true)
            }
            Action::Flush => {
                self.seen.borrow_mut().flushes += 1;
                done(true)
            }
            Action::Detach { .. } => {
                self.window = None;
                done(true)
            }
        }
    }
}

impl Link for Pilot {
    type Error = ();

    fn call(&mut self, label: u32, words: Words, window: Option<u64>) -> Result<Words, ()> {
        self.seen.borrow_mut().sent.push(words);
        if let Some(lie) = self.lie.take() {
            return Ok(lie);
        }
        let call = Call {
            caller: CALLER,
            label,
            bytes: 0,
            handles: u8::from(window.is_some()),
            words,
        };
        Ok(self.drive(&call, window))
    }
}

impl Pilot {
    /// Le service meurt et revient : il a tout oublié, la fenêtre aussi.
    pub fn restart(&mut self) {
        self.server = Server::new(self.geometry, self.writable);
        self.window = None;
    }
}

/// La fenêtre du client : des octets partagés avec le pilote.
pub struct Mem(pub u64, pub Shared);

impl Window for Mem {
    fn handle(&self) -> u64 {
        self.0
    }
    fn bytes(&self) -> u64 {
        self.1.borrow().len() as u64
    }
    fn copy_out(&self, offset: u64, buf: &mut [u8]) -> bool {
        let memory = self.1.borrow();
        let Some(from) = memory.get(offset as usize..offset as usize + buf.len()) else {
            return false;
        };
        buf.copy_from_slice(from);
        true
    }
}

pub const HANDLE: u64 = 0x33;

/// Un service devant `disk`, et la fenêtre de `window` octets à lui
/// confier. `writable` : il laisserait écrire qui le demanderait.
pub fn pilot(
    disk: Vec<u8>,
    sector: usize,
    writable: bool,
    window: usize,
) -> (Pilot, Mem, Rc<RefCell<Seen>>) {
    let geometry = Geometry::new(sector as u32, (disk.len() / sector) as u64).unwrap();
    let seen = Rc::new(RefCell::new(Seen {
        disk,
        ..Seen::default()
    }));
    let memory: Shared = Rc::new(RefCell::new(vec![0u8; window]));
    let pilot = Pilot {
        server: Server::new(geometry, writable),
        geometry,
        writable,
        sector,
        memory: (HANDLE, Rc::clone(&memory)),
        window: None,
        seen: Rc::clone(&seen),
        lie: None,
    };
    (pilot, Mem(HANDLE, memory), seen)
}

pub fn ops(seen: &Rc<RefCell<Seen>>) -> Vec<u64> {
    seen.borrow().sent.iter().map(|words| words[0]).collect()
}

pub fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

/// Un point d'appel dont le service meurt et revient juste avant le
/// `at`-ième appel.
pub struct Restarting {
    pub inner: Pilot,
    pub at: u32,
}

impl Link for Restarting {
    type Error = ();

    fn call(&mut self, label: u32, words: Words, window: Option<u64>) -> Result<Words, ()> {
        if self.at == 0 {
            self.inner.restart();
        }
        self.at = self.at.wrapping_sub(1);
        self.inner.call(label, words, window)
    }
}

impl WindowMut for Mem {
    fn copy_in(&self, offset: u64, data: &[u8]) -> bool {
        let mut memory = self.1.borrow_mut();
        let Some(to) = memory.get_mut(offset as usize..offset as usize + data.len()) else {
            return false;
        };
        to.copy_from_slice(data);
        true
    }
}
