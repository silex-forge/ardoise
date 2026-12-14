//! Ce que les services d'Ardoise partagent au-dessus de `basalte-sys`.
//!
//! - [`Buffer`] : le tampon de messages du fil initial (les octets d'un
//!   message). C'est le seul code `unsafe` des services, avec leur point
//!   d'entrée.
//! - [`FsLink`] : l'appel au noyau d'un client du protocole de fichiers.
//!   Un programme d'un autre dépôt (l'explorateur) recopie cette
//!   réalisation au-dessus de son propre `basalte-sys`.
//! - [`Line`] : une ligne du journal, sans allocation.
#![no_std]

use ardoise_proto::{DATA_MAX, LABEL, Link, Words};
use basalte_abi::BUFFER_DATA;
use basalte_manifest::StartWord;
use basalte_sys::{Error, call, debug_write, message_info};

/// Taille d'une page.
const PAGE: u64 = 4096;

/// Écrit dans le journal du noyau. Sans journal, le service continue : il
/// ne dépend pas d'être lu.
pub fn say(text: &[u8]) {
    let _ = debug_write(text);
}

/// Octets de données annoncés par le mot `info` d'un message (bits 0 à
/// 8), plafonnés à un message.
#[must_use]
pub fn data_len(info: u64) -> usize {
    usize::try_from(info & 0x1FF).map_or(DATA_MAX, |len| len.min(DATA_MAX))
}

/// Étiquette de protocole du mot `info` d'un message (bits 16 à 47).
#[must_use]
pub fn protocol(info: u64) -> u32 {
    u32::try_from(info >> 16 & 0xFFFF_FFFF).unwrap_or(0)
}

/// Poignées jointes à un message, d'après son mot `info` (bits 9 à 11).
#[must_use]
pub const fn handles(info: u64) -> u64 {
    info >> 9 & 7
}

/// Le tampon de messages du fil initial d'un service.
#[derive(Debug)]
pub struct Buffer {
    /// Adresse de la page du tampon.
    messages: u64,
}

impl Buffer {
    /// Le tampon désigné par le mot de départ ; `None` si `init` n'en a
    /// pas donné.
    ///
    /// # Safety
    ///
    /// `word` est le mot de départ reçu d'`init` par le fil initial, qui
    /// ne construit qu'un `Buffer` : `init` a projeté à cette adresse une
    /// page en lecture et écriture pour la vie du processus.
    #[allow(unsafe_code)]
    #[must_use]
    pub unsafe fn new(word: u64) -> Option<Self> {
        let messages = StartWord::decode(word).messages;
        if messages == 0 {
            None
        } else {
            Some(Self { messages })
        }
    }

    /// Octet `offset` de la page du tampon, s'il est dans la page.
    fn address(&self, offset: u64) -> Option<*mut u8> {
        if offset >= PAGE {
            return None;
        }
        let address = usize::try_from(self.messages.checked_add(offset)?).ok()?;
        Some(core::ptr::with_exposed_provenance_mut(address))
    }

    /// Pose `data` (au plus 256 octets) comme données du prochain message
    /// envoyé.
    #[allow(unsafe_code)]
    pub fn put(&mut self, data: &[u8]) {
        for (offset, byte) in (BUFFER_DATA..).zip(data.iter().take(DATA_MAX)) {
            if let Some(address) = self.address(offset) {
                // SAFETY: l'octet est dans la page du tampon, projetée en
                // écriture pour la vie du processus (contrat de `new`) ;
                // le noyau n'y touche que pendant un appel de ce fil.
                unsafe { address.write_volatile(*byte) };
            }
        }
    }

    /// Copie dans `data` les données du dernier message reçu.
    #[allow(unsafe_code)]
    pub fn take(&self, data: &mut [u8]) {
        for (offset, byte) in (BUFFER_DATA..).zip(data.iter_mut().take(DATA_MAX)) {
            if let Some(address) = self.address(offset) {
                // SAFETY: l'octet est dans la page du tampon, projetée en
                // lecture pour la vie du processus (contrat de `new`).
                *byte = unsafe { address.read_volatile() };
            }
        }
    }
}

/// Client du protocole de fichiers (`ardoise_proto::Client::new(FsLink…)`).
#[derive(Debug)]
pub struct FsLink<'a> {
    /// Poignée d'appel vers le service (`endpoint:<service>` du manifeste).
    pub endpoint: u64,
    /// Tampon de messages du fil.
    pub buffer: &'a mut Buffer,
}

impl Link for FsLink<'_> {
    type Error = Error;

    fn call(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize), Error> {
        self.buffer.put(data);
        let len = u64::try_from(data.len().min(DATA_MAX)).unwrap_or(0);
        let answer = call(self.endpoint, message_info(len, 0, LABEL, false), words)?;
        let len = data_len(answer.info);
        if let Some(bytes) = reply.get_mut(..len) {
            self.buffer.take(bytes);
        }
        Ok((answer.words, len))
    }
}

/// Une ligne du journal, composée sans allocation ; ce qui dépasse est
/// coupé.
#[derive(Debug)]
pub struct Line {
    bytes: [u8; 120],
    len: usize,
}

impl Default for Line {
    fn default() -> Self {
        Self::new()
    }
}

impl Line {
    /// Ligne vide.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; 120],
            len: 0,
        }
    }

    /// Ajoute `text`, tronqué à la place qui reste (un saut de ligne
    /// tient toujours).
    #[must_use]
    pub fn text(mut self, text: &[u8]) -> Self {
        let room = self.bytes.len().saturating_sub(1).saturating_sub(self.len);
        let text = text.get(..text.len().min(room)).unwrap_or(&[]);
        let end = self.len.saturating_add(text.len());
        if let Some(slot) = self.bytes.get_mut(self.len..end) {
            slot.copy_from_slice(text);
            self.len = end;
        }
        self
    }

    /// Ajoute `value` en décimal.
    #[must_use]
    pub fn decimal(self, value: u64) -> Self {
        let mut digits = [b'0'; 20];
        let mut rest = value;
        let mut first = digits.len();
        for digit in digits.iter_mut().rev() {
            *digit = b'0'.saturating_add(u8::try_from(rest % 10).unwrap_or(0));
            rest /= 10;
            first = first.saturating_sub(1);
            if rest == 0 {
                break;
            }
        }
        let digits = digits.get(first..).unwrap_or(b"?");
        self.text(digits)
    }

    /// Écrit la ligne au journal, suivie d'un saut.
    pub fn say(mut self) {
        if let Some(last) = self.bytes.get_mut(self.len) {
            *last = b'\n';
            self.len = self.len.saturating_add(1);
        }
        say(self.bytes.get(..self.len).unwrap_or(b"?\n"));
    }
}

/// Écrit `<name>: FAILED <why>` et termine le processus avec `code`.
pub fn fail(name: &[u8], why: &[u8], code: u64) -> ! {
    Line::new().text(name).text(b": FAILED ").text(why).say();
    basalte_sys::process_exit(code)
}

/// Code de sortie définitif de Basalte : le superviseur ne relance pas.
pub use basalte_manifest::EXIT_DEFINITIVE;

/// Code de sortie : appel au noyau refusé. Ce n'est pas le code définitif
/// de Basalte (3) : le superviseur relance.
pub const EXIT_KERNEL: u64 = 4;
