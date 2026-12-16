//! La boucle d'un service de fichiers sur Basalte : recevoir, faire servir
//! par `ardoise-serve`, répondre. Partagée par `ardoised` et `ext4d`.
//!
//! À part d'`ardoise-rt` : elle tire `ardoise-serve`, donc `alloc` et un
//! allocateur, dont un client (l'explorateur, un témoin) n'a pas besoin.
//!
//! [`serve_derivable`] sert aussi les **poignées dérivées** : un client
//! demande une poignée bornée à un dossier de son sous-arbre, que le
//! service fait fabriquer par le noyau, étiquetée, et joint à la réponse.
//! Seul le détenteur de `RECEIVE` avec `DUPLICATE` peut étiqueter une
//! poignée ; `init` ne donne au service que `RECEIVE` sur son point de
//! réception. Le service sert donc ses clients sur un point de réception
//! à lui (`endpoint_create`, tous les droits), et un second fil, le
//! **relais**, reçoit sur celui d'`init` et fait passer chaque demande
//! par une poignée étiquetée comme l'appelant, sans lire ni changer ses
//! octets.
#![no_std]

extern crate alloc;

use alloc::boxed::Box;

use ardoise_proto::{DATA_MAX, LABEL, Request, Status, Words};
use ardoise_rt::{Buffer, EXIT_KERNEL, data_len, fail, handles, protocol};
use ardoise_serve::{DERIVED, Server, Volume};
use core::cell::RefCell;

use basalte_sys::{
    ACCESS_READ, ACCESS_WRITE, DUPLICATE_SET_TAG, INFO_NOTIFICATION, INIT_SELF, Message, Rights,
    THREAD_SPEC_VERSION, ThreadSpec, call, clock_now, endpoint_create, endpoint_revoke,
    handle_close, handle_duplicate, memory_create, memory_map, message_info, receive, reply,
    thread_create,
};

/// Droits d'une poignée dérivée donnée à un client : appeler, la
/// redonner à un enfant (`process_grant`), la passer dans un message.
const GIVEN: Rights = Rights::TAGGED;

/// Le relais : son tampon de messages et sa pile, à cette adresse du
/// service (une page, puis la pile après une page de garde).
const RELAY_VA: u64 = 347 << 30;
const RELAY_STACK_PAGES: u64 = 16;
const PAGE: u64 = 4096;
/// La pile, après le tampon et la page de garde ; son sommet.
const RELAY_STACK_VA: u64 = RELAY_VA + 2 * PAGE;
const RELAY_STACK_TOP: u64 = RELAY_STACK_VA + RELAY_STACK_PAGES * PAGE;

/// Appelants d'`init` dont le relais garde la poignée étiquetée.
const RELAYED_MAX: usize = 16;

/// La réponse d'une demande servie par `server`.
fn answer<V: Volume>(
    message: &Message,
    data: &mut [u8; DATA_MAX],
    out: &mut [u8; DATA_MAX],
    last: &mut u64,
    buffer: &RefCell<Buffer>,
    server: &mut Server<V>,
    spy: &mut impl FnMut(Words, &[u8]),
) -> (Words, usize) {
    let len = data_len(message.info);
    // Une longueur que le noyau ne produit pas : refusée.
    let Some(bytes) = data.get_mut(..len) else {
        return ([Status::BadRequest.code(), 0, 0, 0], 0);
    };
    buffer.borrow().take(bytes);
    spy(message.words, bytes);
    if protocol(message.info) != LABEL || handles(message.info) != 0 {
        return ([Status::BadRequest.code(), 0, 0, 0], 0);
    }
    *last = clock_now(0).unwrap_or(*last);
    server.serve(message.label, message.words, bytes, *last, out)
}

/// Sert `server` sur le point de réception `endpoint`, sans fin : chaque
/// demande du protocole `SFS1` reçoit sa réponse, l'appelant étant celui
/// que le noyau nomme. `spy` voit chaque demande avant qu'elle soit servie
/// (les scénarios s'en servent ; un service livré n'y met rien).
///
/// Le tampon de messages est partagé : pendant qu'une demande est servie,
/// la boucle ne le tient pas, et le volume peut s'en servir pour ses
/// propres appels (un service de blocs à qui confier une mémoire).
pub fn serve<V: Volume>(
    name: &[u8],
    endpoint: u64,
    buffer: &RefCell<Buffer>,
    server: &mut Server<V>,
    mut spy: impl FnMut(Words, &[u8]),
) -> ! {
    let mut data = [0u8; DATA_MAX];
    let mut out = [0u8; DATA_MAX];
    let mut last = 0u64;
    loop {
        let message = match receive(endpoint, u64::MAX) {
            Ok(message) if message.info & INFO_NOTIFICATION != 0 => continue,
            Ok(message) => message,
            Err(_) => fail(name, b"receive", EXIT_KERNEL),
        };
        let (words, len) = answer(
            &message, &mut data, &mut out, &mut last, buffer, server, &mut spy,
        );
        buffer.borrow_mut().put(out.get(..len).unwrap_or(&[]));
        let len = u64::try_from(len).unwrap_or(0);
        // Un appelant mort entre-temps : sa réponse est perdue, pas le service.
        let _ = reply(message_info(len, 0, LABEL, false), words);
    }
}

/// Comme [`serve`], les clients pouvant dériver des poignées (voir le
/// module) : `endpoint` est le point de réception qu'`init` donne, servi
/// par le relais ; le service répond sur le sien. Les poignées dérivées
/// ne survivent pas au service : relancé, il en refait à la demande.
pub fn serve_derivable<V: Volume>(
    name: &'static [u8],
    endpoint: u64,
    buffer: &RefCell<Buffer>,
    server: &mut Server<V>,
    mut spy: impl FnMut(Words, &[u8]),
) -> ! {
    let Ok(inner) = endpoint_create() else {
        fail(name, b"endpoint", EXIT_KERNEL)
    };
    start_relay(name, endpoint, inner);
    server.allow_derive();
    let mut data = [0u8; DATA_MAX];
    let mut out = [0u8; DATA_MAX];
    let mut last = 0u64;
    loop {
        let message = match receive(inner, u64::MAX) {
            Ok(message) if message.info & INFO_NOTIFICATION != 0 => continue,
            Ok(message) => message,
            Err(_) => fail(name, b"receive", EXIT_KERNEL),
        };
        let (words, len) = answer(
            &message, &mut data, &mut out, &mut last, buffer, server, &mut spy,
        );
        buffer.borrow_mut().put(out.get(..len).unwrap_or(&[]));
        let len = u64::try_from(len).unwrap_or(0);
        match server.take_given() {
            None => {
                let _ = reply(message_info(len, 0, LABEL, false), words);
            }
            Some(tag) => give(inner, tag, words, len, buffer, server),
        }
        // Après la réponse : qui renonce à sa poignée reçoit d'abord son
        // « fait ».
        while let Some(tag) = server.take_revoked() {
            let _ = endpoint_revoke(inner, u64::MAX, tag);
        }
    }
}

/// Répond à une dérivation acceptée en joignant la poignée `tag`,
/// fabriquée à l'instant. Si le noyau ne la fabrique ou ne la donne pas
/// (l'appelant n'accepte aucune poignée), elle est oubliée et la demande
/// refusée.
fn give<V: Volume>(
    inner: u64,
    tag: u64,
    words: Words,
    len: u64,
    buffer: &RefCell<Buffer>,
    server: &mut Server<V>,
) {
    let rights = u64::from(GIVEN.bits());
    let refused = |status: Status| {
        let _ = reply(message_info(0, 0, LABEL, false), [status.code(), 0, 0, 0]);
    };
    let Ok(handle) = handle_duplicate(inner, rights, tag, DUPLICATE_SET_TAG) else {
        server.forget(tag);
        refused(Status::Limit);
        return;
    };
    buffer.borrow_mut().attach(handle, GIVEN);
    if reply(message_info(len, 1, LABEL, false), words).is_err() {
        // La poignée est restée ici, l'appel est toujours tenu.
        let _ = handle_close(handle);
        server.forget(tag);
        refused(Status::BadRequest);
    }
}

/// Ce que le relais tient : le point de réception d'`init`, celui du
/// service, son tampon, les poignées étiquetées déjà faites.
struct Relay {
    name: &'static [u8],
    outer: u64,
    inner: u64,
    buffer: Buffer,
    /// (étiquette d'`init`, poignée `SEND` étiquetée ainsi) ; 0 : libre.
    relayed: [(u64, u64); RELAYED_MAX],
    next: usize,
}

/// Lance le relais : son tampon de messages et sa pile sont projetés à
/// [`RELAY_VA`], son état vit sur le tas autant que le processus.
#[allow(unsafe_code)]
fn start_relay(name: &'static [u8], outer: u64, inner: u64) {
    let rw = ACCESS_READ | ACCESS_WRITE;
    let me = u64::from(INIT_SELF);
    let (Ok(messages), Ok(stack)) = (memory_create(1), memory_create(RELAY_STACK_PAGES)) else {
        fail(name, b"relay memory", EXIT_KERNEL)
    };
    if memory_map(me, messages, RELAY_VA, 0, 1, rw).is_err()
        || memory_map(me, stack, RELAY_STACK_VA, 0, RELAY_STACK_PAGES, rw).is_err()
    {
        fail(name, b"relay map", EXIT_KERNEL);
    }
    // SAFETY: la page à `RELAY_VA` vient d'être projetée en lecture et
    // écriture, jamais retirée ; elle est le tampon du relais, déclaré
    // ci-dessous, et seul le relais se sert de ce `Buffer`.
    let buffer = unsafe { Buffer::at(RELAY_VA) };
    let relay = Box::leak(Box::new(Relay {
        name,
        outer,
        inner,
        buffer,
        relayed: [(0, 0); RELAYED_MAX],
        next: 0,
    }));
    let spec = ThreadSpec {
        version: THREAD_SPEC_VERSION,
        entry: relay_main as *const () as u64,
        stack: RELAY_STACK_TOP,
        arg: core::ptr::from_mut(relay) as u64,
        handles: messages,
        ..ThreadSpec::default()
    };
    if thread_create(me, &spec).is_err() {
        fail(name, b"relay thread", EXIT_KERNEL);
    }
}

/// Le fil du relais.
#[allow(unsafe_code)]
extern "C" fn relay_main(arg: u64) -> ! {
    let address = usize::try_from(arg).unwrap_or(0);
    // SAFETY: `arg` est l'adresse du `Relay` laissé sur le tas par
    // `start_relay` pour ce seul fil ; personne d'autre n'y touche.
    let relay = unsafe { &mut *core::ptr::with_exposed_provenance_mut::<Relay>(address) };
    relay.run()
}

impl Relay {
    fn run(&mut self) -> ! {
        loop {
            let message = match receive(self.outer, u64::MAX) {
                Ok(message) if message.info & INFO_NOTIFICATION != 0 => continue,
                Ok(message) => message,
                Err(_) => fail(self.name, b"relay receive", EXIT_KERNEL),
            };
            self.relay(&message);
        }
    }

    /// Fait servir `message` sous l'étiquette de son appelant et rend la
    /// réponse, poignée dérivée comprise.
    fn relay(&mut self, message: &Message) {
        let refuse = |status: Status| {
            let _ = reply(message_info(0, 0, LABEL, false), [status.code(), 0, 0, 0]);
        };
        // Le noyau refuse déjà toute poignée (le relais n'en accepte
        // aucune) ; une étiquette dérivée ne vient jamais d'`init`.
        if protocol(message.info) != LABEL || handles(message.info) != 0 {
            return refuse(Status::BadRequest);
        }
        if message.label & DERIVED != 0 {
            return refuse(Status::Denied);
        }
        let Some(handle) = self.handle_for(message.label) else {
            return refuse(Status::Limit);
        };
        let len = u64::try_from(data_len(message.info)).unwrap_or(0);
        self.buffer.accept(1);
        let Ok(answer) = call(handle, message_info(len, 0, LABEL, false), message.words) else {
            return refuse(Status::Io);
        };
        let len = u64::try_from(data_len(answer.info)).unwrap_or(0);
        if handles(answer.info) == 0 {
            let _ = reply(message_info(len, 0, LABEL, false), answer.words);
            return;
        }
        let given = self.buffer.received();
        self.buffer.attach(given, GIVEN);
        if reply(message_info(len, 1, LABEL, false), answer.words).is_err() {
            // L'appelant n'accepte pas de poignée : la dérivation est
            // défaite par la poignée elle-même, puis refusée.
            let mut none = [0u8; DATA_MAX];
            if let Some((words, 0)) = Request::Release.encode(&mut none) {
                let _ = call(given, message_info(0, 0, LABEL, false), words);
            }
            let _ = handle_close(given);
            refuse(Status::BadRequest);
        }
    }

    /// La poignée étiquetée `label` vers le point de réception du service,
    /// faite au premier appel ; la plus ancienne est fermée quand il n'y a
    /// plus de place.
    fn handle_for(&mut self, label: u64) -> Option<u64> {
        if let Some(&(_, handle)) = self.relayed.iter().find(|&&(l, h)| h != 0 && l == label) {
            return Some(handle);
        }
        let rights = u64::from(Rights::SEND.bits());
        let handle = handle_duplicate(self.inner, rights, label, DUPLICATE_SET_TAG).ok()?;
        let slot = self.relayed.get_mut(self.next)?;
        if slot.1 != 0 {
            let _ = handle_close(slot.1);
        }
        *slot = (label, handle);
        self.next = self
            .next
            .checked_add(1)
            .filter(|&next| next < RELAYED_MAX)
            .unwrap_or(0);
        Some(handle)
    }
}
