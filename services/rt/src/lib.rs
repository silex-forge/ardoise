//! Ce que les services d'Ardoise partagent au-dessus de `basalte-sys`.
//!
//! - [`Buffer`] : le tampon de messages du fil initial (les octets d'un
//!   message). C'est le seul code `unsafe` des services, avec leur point
//!   d'entrée.
//! - [`FsLink`] : l'appel au noyau d'un client du protocole de fichiers.
//!   Un programme d'un autre dépôt (l'explorateur) recopie cette
//!   réalisation au-dessus de son propre `basalte-sys`.
//! - [`Line`] et [`say`] : une ligne du journal, sans allocation, par le
//!   journal du service (`caps = [log]`, tout noyau) ou, sans lui, par
//!   l'appel de développement.
#![no_std]

use ardoise_proto::{DATA_MAX, LABEL, Link, Words};
use basalte_abi::{BUFFER_ACCEPT, BUFFER_DATA, BUFFER_HANDLES, BUFFER_RIGHTS};
use basalte_manifest::StartWord;
use basalte_sys::start::{Cap, start_block};
use basalte_sys::{Error, Rights, call, debug_write, handle_close, log_write, message_info};
use core::sync::atomic::{AtomicU64, Ordering};

/// Taille d'une page.
const PAGE: u64 = 4096;

/// Poignée du journal du service (`caps = [log]`), 0 tant qu'aucune n'a
/// été trouvée : posée par [`Buffer::new`].
static LOG: AtomicU64 = AtomicU64::new(0);

/// Octets d'une ligne du journal de service, au plus (`LOG_LINE_MAX` de
/// Basalte).
const LOG_LINE: usize = 120;

/// Écrit la ligne `text` (`<programme>: <texte>`, finie par un saut) dans
/// le journal du noyau. Sans journal, le service continue : il ne dépend
/// pas d'être lu.
///
/// Avec la capacité `log` du manifeste, la ligne passe par le journal du
/// service, présent dans tout noyau : le noyau écrit lui-même le nom du
/// service et le saut, donc le nom du programme et le saut sont retirés
/// (`fs: serving home`). Sans elle, la ligne part telle quelle par
/// l'appel de développement, qu'un noyau livré refuse.
pub fn say(text: &[u8]) {
    let log = LOG.load(Ordering::Relaxed);
    if log == 0 {
        let _ = debug_write(text);
        return;
    }
    let line = text.strip_suffix(b"\n").unwrap_or(text);
    let line = line.get(..line.len().min(LOG_LINE)).unwrap_or(line);
    // Débit épuisé : la ligne est perdue, le noyau le dira à la suivante.
    let _ = log_write(log, own_text(line));
}

/// Écrit désormais par le journal `log` : celui qu'un parent donne à un
/// processus qu'il lance (poignée nommée du bloc de lancement), quand
/// `init` n'en donne pas.
pub fn use_log(log: u64) {
    LOG.store(log, Ordering::Relaxed);
}

/// `line` sans son préfixe `<programme>: ` : un mot sans espace, de 24
/// octets au plus, suivi de deux-points et d'une espace. Une ligne sans
/// ce préfixe est rendue entière.
fn own_text(line: &[u8]) -> &[u8] {
    let head = line.get(..line.len().min(26)).unwrap_or(line);
    match head.windows(2).position(|pair| pair == b": ") {
        Some(at) if !head.get(..at).unwrap_or(&[]).contains(&b' ') => {
            line.get(at.saturating_add(2)..).unwrap_or(line)
        }
        _ => line,
    }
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
    /// page en lecture et écriture pour la vie du processus, et le bloc de
    /// départ du service à l'adresse que ce mot désigne.
    ///
    /// Retient au passage le journal du service, si le manifeste en donne
    /// un (`caps = [log]`) : [`say`] écrit alors par lui.
    #[allow(unsafe_code)]
    #[must_use]
    pub unsafe fn new(word: u64) -> Option<Self> {
        // SAFETY: par le contrat de cette fonction, `word` est le mot de
        // départ d'un service lancé par `init` : c'est celui de
        // `start_block`.
        if let Ok(block) = unsafe { start_block(word) }
            && let Some(log) = block.handle(Cap::Log)
        {
            LOG.store(u64::from(log), Ordering::Relaxed);
        }
        let messages = StartWord::decode(word).messages;
        if messages == 0 {
            None
        } else {
            Some(Self { messages })
        }
    }

    /// Le tampon de messages d'un autre fil du service, à l'adresse
    /// `messages`.
    ///
    /// # Safety
    ///
    /// Une page est projetée à `messages` en lecture et écriture pour la
    /// vie du processus ; c'est le tampon déclaré à `thread_create` du fil
    /// qui se servira de ce `Buffer`, et de lui seul.
    #[allow(unsafe_code)]
    #[must_use]
    pub const unsafe fn at(messages: u64) -> Self {
        Self { messages }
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

    /// Joint `handle` au prochain message envoyé, réduit à `rights` :
    /// l'appel doit annoncer une poignée.
    #[allow(unsafe_code)]
    pub fn attach(&mut self, handle: u64, rights: Rights) {
        // Une poignée qui ne tient pas dans 32 bits n'existe pas : 0 est
        // refusé par le noyau.
        let handle = u32::try_from(handle).unwrap_or(0).to_le_bytes();
        let rights = rights.bits().to_le_bytes();
        let fields = (BUFFER_HANDLES..)
            .zip(handle)
            .chain((BUFFER_RIGHTS..).zip(rights));
        for (offset, byte) in fields {
            if let Some(address) = self.address(offset) {
                // SAFETY: comme `put`.
                unsafe { address.write_volatile(byte) };
            }
        }
    }

    /// Accepte au plus `count` poignées dans le prochain message reçu (le
    /// noyau remet ce mot à 0 à chaque message livré).
    #[allow(unsafe_code)]
    pub fn accept(&mut self, count: u64) {
        for (offset, byte) in (BUFFER_ACCEPT..).zip(count.to_le_bytes()) {
            if let Some(address) = self.address(offset) {
                // SAFETY: comme `put`.
                unsafe { address.write_volatile(byte) };
            }
        }
    }

    /// La première poignée installée par le dernier message reçu (à lire
    /// seulement si son mot `info` en annonce une).
    #[allow(unsafe_code)]
    #[must_use]
    pub fn received(&self) -> u64 {
        let mut raw = [0u8; 4];
        for (offset, byte) in (BUFFER_HANDLES..).zip(raw.iter_mut()) {
            if let Some(address) = self.address(offset) {
                // SAFETY: comme `take`.
                *byte = unsafe { address.read_volatile() };
            }
        }
        u64::from(u32::from_le_bytes(raw))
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

    fn call_taking(
        &mut self,
        words: Words,
        data: &[u8],
        reply: &mut [u8; DATA_MAX],
    ) -> Result<(Words, usize, Option<u64>), Error> {
        self.buffer.put(data);
        self.buffer.accept(1);
        let len = u64::try_from(data.len().min(DATA_MAX)).unwrap_or(0);
        let answer = call(self.endpoint, message_info(len, 0, LABEL, false), words)?;
        let given = (handles(answer.info) == 1).then(|| self.buffer.received());
        let len = data_len(answer.info);
        if let Some(bytes) = reply.get_mut(..len) {
            self.buffer.take(bytes);
        }
        Ok((answer.words, len, given))
    }

    fn discard(&mut self, handle: u64) {
        let _ = handle_close(handle);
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
