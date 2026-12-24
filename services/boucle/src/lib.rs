//! La boucle d'un service de fichiers sur Basalte : recevoir, faire servir
//! par `ardoise-serve`, répondre. Partagée par `ardoised` et `ext4d`.
//!
//! À part d'`ardoise-rt` : elle tire `ardoise-serve`, donc `alloc` et un
//! allocateur, dont un client (l'explorateur, un témoin) n'a pas besoin.
//!
//! [`serve_derivable`] sert aussi les **poignées dérivées** : un client
//! demande une poignée bornée à un dossier de son sous-arbre, que le
//! service fait fabriquer par le noyau, étiquetée, et joint à la réponse.
//! Étiqueter demande `DUPLICATE` sur le point de réception : le manifeste
//! le donne par `receive+tag` (Basalte 0.14.0), jamais avec `MANAGE`. Les
//! étiquettes dérivées sont dans l'espace du serveur (bit 63,
//! `SERVER_TAG`), le seul que le service puisse révoquer sans `MANAGE`.
#![no_std]

use ardoise_proto::{DATA_MAX, LABEL, Status, Words};
use ardoise_rt::{Buffer, EXIT_KERNEL, data_len, fail, handles, protocol, say};
use ardoise_serve::{
    DERIVED, DERIVED_MAX, Readmission, ReadmitError, Server, Volume, derive_epoch, wipe_secrets,
};
use core::cell::RefCell;

use basalte_sys::{
    DUPLICATE_SET_TAG, INFO_NOTIFICATION, Message, Rights, SERVER_TAG, clock_now, endpoint_revoke,
    handle_close, handle_duplicate, message_info, receive, reply,
};

/// Droits d'une poignée dérivée donnée à un client : appeler, la
/// redonner à un enfant (`process_grant`), la passer dans un message.
const GIVEN: Rights = Rights::TAGGED;

// Les étiquettes dérivées d'`ardoise-serve` sont celles que le noyau
// laisse révoquer à un serveur.
const _: () = assert!(DERIVED == SERVER_TAG);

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
    // L'heure UTC du noyau (genre 1), 0 sans elle : une date inconnue,
    // jamais l'horloge du démarrage prise pour une date (0.20.0).
    *last = clock_now(1).unwrap_or(0);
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
    spy: impl FnMut(Words, &[u8]),
) -> ! {
    serve_with(name, endpoint, buffer, server, spy, |_, _| Ok(()))
}

fn serve_with<V: Volume>(
    name: &[u8],
    endpoint: u64,
    buffer: &RefCell<Buffer>,
    server: &mut Server<V>,
    mut spy: impl FnMut(Words, &[u8]),
    mut reformatted: impl FnMut(&mut Server<V>, Readmission) -> Result<(), ReadmitError>,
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
        let (mut words, mut len) = answer(
            &message, &mut data, &mut out, &mut last, buffer, server, &mut spy,
        );
        // Le volume reformaté (activation du chiffrement) ou déverrouillé :
        // l'admission se refait **avant** la réponse (0.21.4), un
        // déverrouillage qu'elle ne suit pas est répondu par son échec.
        let answered = server.readmitted(words, &mut reformatted);
        if answered != words {
            words = answered;
            len = 0;
        }
        buffer.borrow_mut().put(out.get(..len).unwrap_or(&[]));
        let len = u64::try_from(len).unwrap_or(0);
        match server.take_given() {
            // Un appelant mort entre-temps : sa réponse est perdue, pas le
            // service.
            None => {
                let _ = reply(message_info(len, 0, LABEL, false), words);
            }
            Some(tag) => give(endpoint, tag, words, len, buffer, server),
        }
        // Une opération de clés que le périphérique a contrariée : dite au
        // journal comme au client (relecture de la 0.22.0, M1). Aucun
        // secret dans ces lignes.
        if let Some(notice) = server.take_key_notice() {
            say(notice.line());
        }
        // Après la réponse : qui renonce à sa poignée reçoit d'abord son
        // « fait ».
        revoke(endpoint, server);
        // Une demande de clés : la phrase reçue et la clé de secours
        // rendue ne restent ni dans les tampons de la boucle ni dans la
        // page de messages (0.21.1, relecture A3).
        if wipe_secrets(message.words, &mut data, &mut out) {
            buffer.borrow_mut().put(&[0; DATA_MAX]);
        }
    }
}

/// Révoque au noyau chaque étiquette que le service a retirée de sa table.
/// `basalte_sys::endpoint_revoke` reprend de lui-même les appels bornés
/// jusqu'à ce que plus rien de visé ne vive (Basalte `b77e720`,
/// `user/sys/src/lib.rs`) : un appel par étiquette suffit (constat A10 de
/// l'audit du 2026-12-24, qui tombe à cette révision). Une révocation que
/// le noyau refuse est dite au journal, et l'étiquette rendue au service,
/// qui la représentera après la demande suivante, dans la limite de ce
/// qu'il garde (`Server::revoke_again`). Elle ne donne de toute façon
/// plus aucun droit : sortie de sa table, jamais redonnée, coupée à la
/// relance suivante.
fn revoke<V: Volume>(endpoint: u64, server: &mut Server<V>) {
    let mut failed = [0u64; DERIVED_MAX];
    let mut count = 0usize;
    while let Some(tag) = server.take_revoked() {
        if endpoint_revoke(endpoint, u64::MAX, tag).is_err()
            && let Some(slot) = failed.get_mut(count)
        {
            *slot = tag;
            count = count.saturating_add(1);
        }
    }
    if count > 0 {
        say(b"a derived handle could not be revoked, will be tried again");
    }
    for tag in failed.iter().take(count) {
        server.revoke_again(*tag);
    }
}

/// Comme [`serve`], les clients pouvant dériver des poignées (voir le
/// module) ; le point de réception doit venir de `receive+tag`, sans quoi
/// chaque dérivation est refusée (`Limit`). Les poignées dérivées ne
/// survivent pas au service : relancé, il coupe d'abord celles du processus
/// d'avant, puis en refait à la demande, sous d'autres étiquettes (0.21.7).
/// Après une activation du chiffrement, qui reformate le volume et oublie
/// droits et poignées (0.19.0), et après un déverrouillage (0.21.3),
/// `reformatted` refait l'admission.
pub fn serve_derivable<V: Volume>(
    name: &[u8],
    endpoint: u64,
    buffer: &RefCell<Buffer>,
    server: &mut Server<V>,
    spy: impl FnMut(Words, &[u8]),
    reformatted: impl FnMut(&mut Server<V>, Readmission) -> Result<(), ReadmitError>,
) -> ! {
    // Le noyau garde les poignées des clients quand le service est relancé
    // (même point de réception) : celles qu'un processus d'avant a dérivées
    // vivent encore, sous des étiquettes que celui-ci ne connaît pas
    // (constat A2 de l'audit du 2026-12-24). Avant de servir, elles sont
    // toutes coupées (le filtre `SERVER_TAG` est celui que `RECEIVE` permet),
    // et les étiquettes de ce processus partent de son époque, plus grande
    // que tout numéro donné avant lui. Si l'une des deux protections manque
    // (révocation refusée, ni horloge ni aléa), personne ne dérive.
    let cut = endpoint_revoke(endpoint, SERVER_TAG, SERVER_TAG).is_ok();
    let clock = clock_now(0).ok();
    match derive_epoch(cut, clock, basalte_sys::hardware_random()) {
        Some(epoch) => server.allow_derive(epoch),
        None if cut => say(b"neither clock nor randomness for an epoch, no derived handle"),
        None => say(b"derived handles of a previous run not revoked, none will be given"),
    }
    serve_with(name, endpoint, buffer, server, spy, reformatted)
}

/// Répond à une dérivation acceptée en joignant la poignée `tag`,
/// fabriquée à l'instant. Si le noyau ne la fabrique ou ne la donne pas
/// (l'appelant n'accepte aucune poignée), elle est oubliée et la demande
/// refusée.
fn give<V: Volume>(
    endpoint: u64,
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
    let Ok(handle) = handle_duplicate(endpoint, rights, tag, DUPLICATE_SET_TAG) else {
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
