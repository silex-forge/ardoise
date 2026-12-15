//! La boucle d'un service de fichiers sur Basalte : recevoir, faire servir
//! par `ardoise-serve`, répondre. Partagée par `ardoised` et `ext4d`.
//!
//! À part d'`ardoise-rt` : elle tire `ardoise-serve`, donc `alloc` et un
//! allocateur, dont un client (l'explorateur, un témoin) n'a pas besoin.
#![no_std]

use ardoise_proto::{DATA_MAX, LABEL, Status};
use ardoise_rt::{Buffer, EXIT_KERNEL, data_len, fail, handles, protocol};
use ardoise_serve::{Server, Volume};
use core::cell::RefCell;

use basalte_sys::{INFO_NOTIFICATION, clock_now, message_info, receive, reply};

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
    mut spy: impl FnMut([u64; 4], &[u8]),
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
        let len = data_len(message.info);
        // Une longueur que le noyau ne produit pas : rien à répondre.
        let Some(bytes) = data.get_mut(..len) else {
            continue;
        };
        buffer.borrow().take(bytes);
        spy(message.words, bytes);
        let (words, len) = if protocol(message.info) != LABEL || handles(message.info) != 0 {
            ([Status::BadRequest.code(), 0, 0, 0], 0)
        } else {
            last = clock_now(0).unwrap_or(last);
            server.serve(message.label, message.words, bytes, last, &mut out)
        };
        buffer.borrow_mut().put(out.get(..len).unwrap_or(&[]));
        let len = u64::try_from(len).unwrap_or(0);
        // Un appelant mort entre-temps : sa réponse est perdue, pas le service.
        let _ = reply(message_info(len, 0, LABEL, false), words);
    }
}
