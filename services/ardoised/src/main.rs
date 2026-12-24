//! Service de fichiers d'Ardoise, processus isolé sur Basalte.
//!
//! Le manifeste ne lui donne que son point de réception :
//!
//! ```text
//! caps = [receive+tag]
//! ```
//!
//! Toute la logique est ailleurs : `ardoise-core` (le système de
//! fichiers), `ardoise-serve` (le protocole, les droits, les poignées).
//! Ce fichier fabrique le volume et fait les appels au noyau : recevoir
//! une demande, la faire servir, répondre aussitôt.
//!
//! **Par défaut, le volume est en mémoire** : formaté à chaque démarrage
//! du service avec quelques fichiers d'accueil, il ne survit ni à l'arrêt
//! de la machine ni à la mort du service. Le service le dit au journal.
//!
//! **Construit avec `partition`**, le volume est sur la partition d'essai
//! `silex-essai`, que le relais d'écriture de Quartz lui sert, et rien
//! d'autre (`caps = [receive+tag, endpoint:partition, log]`) : monté s'il y est,
//! formaté si elle est vierge, refusé sinon sans une écriture (module
//! `partition`). Ce qu'un client valide survit à l'arrêt.
//!
//! **Les droits** (0.17.0) viennent de la table des clients que
//! l'assemblage donne à la construction (variable `ARDOISE_CLIENTS`,
//! forme dans `ardoise_serve::parse_table`) : pour chaque rang du
//! manifeste, un nom et un espace. Chacun a son dossier privé
//! `prive/<nom>`, que nul autre n'atteint ; `partage` reçoit `home`, et
//! son dossier privé par une poignée (demande 15) ; `prive`, son dossier
//! privé seul. Un rang absent de la table est refusé. Les fichiers que la
//! table nomme sont repris de `home` dans le dossier privé, validés avant
//! de servir. Une table douteuse arrête le service sans rien servir.
//!
//! **Les quotas** (0.18.0) viennent de la même table : le dossier privé de
//! chaque client `prive` est un compte à lui, borné par son quota, sa place
//! gardée contre les autres ; `home` et les dossiers privés des clients
//! `partage`, un compte commun borné par la somme des leurs. Un volume
//! d'avant est repris dans ces comptes au premier démarrage, avant de
//! servir. Un compte qui ne peut pas être rangé est dit au journal
//! (`FAILED`) ; le service sert quand même.
//!
//! **Le chiffrement au repos** (0.19.0) : le client des clés de la table
//! (`+cles`, le bureau) active le chiffrement — la partition est
//! reformatée en volume chiffré neuf, l'admission refaite —, déverrouille
//! par la phrase ou la clé de secours, change la phrase, tourne la clé
//! maîtresse. Les dossiers privés des clients `prive` sont alors chiffrés.
//! L'aléa vient du processeur (`rdrand`, par Basalte), filtré (un mot nul,
//! plein ou répété est refusé) puis passé au générateur d'Onyx qui le
//! mêle à chaque tirage ; sans lui, rien de chiffré ne s'écrit et le
//! service le dit. Aucun secret ne va au journal.
//!
//! **Sans table**, comme avant : tout appelant que le manifeste autorise
//! reçoit `home` en écriture, aucun dossier privé ; le service le dit au
//! journal. Le dossier `system` n'est donné à personne. Un client peut
//! dériver une poignée bornée à l'un de ses dossiers, en lecture seule
//! s'il le veut, et la transmettre (`ardoise_boucle::serve_derivable` ;
//! le manifeste donne `receive+tag`).
#![no_std]
#![no_main]

extern crate alloc;

#[cfg(not(feature = "partition"))]
mod memory;
#[cfg(feature = "partition")]
mod partition;

use ardoise_boucle::serve_derivable;
#[cfg(feature = "partition")]
use ardoise_core::WriteOptions;
use ardoise_proto::{Status, WipeOnFree};
use ardoise_rt::{Buffer, EXIT_DEFINITIVE, EXIT_KERNEL, Line, say};
#[cfg(feature = "partition")]
use ardoise_serve::ArdoiseVolume;
use ardoise_serve::{
    Accounted, Adoption, GrantError, Readmission, ReadmitError, SHARED_DIR, Server, Space, Volume,
    parse_table,
};
use basalte_sys::heap::{ProcessHeap, heap_words};
use basalte_sys::{clock_now, process_exit};

/// Borne du tas : le volume, ses modifications en attente, les tables ;
/// sur la partition, en plus, les 64 Mio d'Argon2id (dérivation de la
/// phrase, 0.19.0).
#[cfg(not(feature = "partition"))]
const HEAP_BYTES: usize = 20 << 20;
#[cfg(feature = "partition")]
const HEAP_BYTES: usize = 96 << 20;

/// Chaque bloc rendu est d'abord effacé (relecture de Silex 0.46.0) : ni
/// contenu déchiffré, ni nom, ni phrase ne reste dans la mémoire libérée,
/// au verrouillage ni après. Les clés, elles, sont des `Key32` d'Onyx,
/// effacées à leur destruction.
#[global_allocator]
static HEAP: WipeOnFree<ProcessHeap<{ heap_words(HEAP_BYTES) }>> =
    WipeOnFree::new(ProcessHeap::new());

/// Poignée de départ : le point de réception.
const ENDPOINT: u64 = 2;

/// Mémoire des modifications en attente, au plus.
const PENDING_BYTES: u64 = 4 << 20;

/// Code de sortie : volume impossible à fabriquer.
const EXIT_VOLUME: u64 = 2;

/// La table des clients, donnée par l'assemblage à la construction ;
/// absente, `home` à tout appelant (comme avant 0.17.0).
const CLIENTS: Option<&str> = option_env!("ARDOISE_CLIENTS");

/// L'aléa du processeur (`rdrand`), mot par mot. Un mot nul, plein ou
/// égal au précédent est refusé : un générateur matériel en panne rend
/// souvent l'un d'eux, et le générateur d'Onyx ne doit pas s'y fier.
#[cfg(feature = "partition")]
struct HardwareEntropy {
    last: u64,
}

#[cfg(feature = "partition")]
impl ardoise_core::EntropySource for HardwareEntropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), ardoise_core::RandomError> {
        for chunk in out.chunks_mut(8) {
            let word = basalte_sys::hardware_random().ok_or(ardoise_core::RandomError)?;
            if word == 0 || word == u64::MAX || word == self.last {
                return Err(ardoise_core::RandomError);
            }
            self.last = word;
            for (byte, value) in chunk.iter_mut().zip(word.to_le_bytes()) {
                *byte = value;
            }
        }
        Ok(())
    }
}

fn fail(why: &[u8], code: u64) -> ! {
    Line::new().text(b"ardoised: FAILED ").text(why).say();
    process_exit(code)
}

/// Pourquoi une admission n'a pas tout donné (0.21.4).
enum Refusal {
    /// Rien ne peut être servi : au démarrage, le service s'arrête.
    Fatal(&'static [u8], u64, Status),
    /// Un compte n'a pas pu être vérifié (aléa, place, volume abîmé…) :
    /// ses clients n'ont aucun droit sur des données ; le reste sert.
    Accounts(Status),
}

/// Donne les droits : ceux de la table des clients, ou `home` à tous. Un
/// client n'a de droit sur des données qu'une fois ses dossiers vérifiés
/// dans son compte (`Server::account`) ; verrouillé, ce qui demande la
/// clé attend le déverrouillage, après lequel l'admission se refait.
fn admit<V: Volume>(server: &mut Server<V>, now: u64) -> Result<(), Refusal> {
    let Some(text) = CLIENTS else {
        if let Err(e) = server.grant_others(SHARED_DIR, true) {
            return Err(Refusal::Fatal(
                b"home not granted",
                EXIT_VOLUME,
                grant_status(e),
            ));
        }
        say(b"ardoised: no client table, every caller shares home, no private folder\n");
        say(b"ardoised: serving home\n");
        return Ok(());
    };
    // Une table douteuse est une erreur de l'assemblage : relancé, le
    // service ne ferait pas mieux.
    let Ok(table) = parse_table(text.as_bytes()) else {
        fail(b"client table refused, nothing served", EXIT_DEFINITIVE)
    };
    for client in &table {
        let line = Line::new()
            .text(b"ardoised: client ")
            .decimal(client.caller)
            .text(b" ")
            .text(client.name)
            .text(match client.space {
                Space::Shared => b" shares home, private folder by handle".as_slice(),
                Space::Private => b" in its private folder only",
            });
        if let Err(e) = server.admit(client, now) {
            line.say();
            return Err(Refusal::Fatal(
                b"private folder refused, nothing served",
                EXIT_DEFINITIVE,
                grant_status(e),
            ));
        }
        line.say();
        for file in &client.adopt {
            let said = match server.adopt(client.caller, file, now) {
                Ok(Adoption::Absent) => continue,
                Ok(Adoption::Moved) => b" moved to its private folder".as_slice(),
                Ok(Adoption::Kept) => b" left in home, its private folder already holds one",
                Err(_) => b" left in home, not movable",
            };
            Line::new()
                .text(b"ardoised: ")
                .text(client.name)
                .text(b": home/")
                .text(file)
                .text(said)
                .say();
        }
    }
    // Un volume chiffré activé avant la 0.21.8 : ses comptes ne sont liés
    // à personne, et rien d'autre ne le dirait à l'utilisateur.
    if server.serves_unbound_accounts() {
        Line::new()
            .text(b"ardoised: encrypted volume made before 0.21.8, private folders NOT bound to their application: swapping them offline is not detected; reformat with a NEW passphrase to bind them")
            .say();
    }
    // Seul `Locked` attend (le déverrouillage refait l'admission) ; tout
    // autre échec refuse les données à ses clients (0.21.4).
    let mut refused = None;
    for accounted in server.account(&table, now) {
        say_account(&accounted);
        match accounted.result {
            Ok(_) | Err(Status::Locked) => {}
            Err(status) => refused = refused.or(Some(status)),
        }
    }
    // Dossiers faits, fichiers et comptes repris : durables avant toute
    // demande.
    if let Err(status) = server.commit() {
        return Err(Refusal::Fatal(
            b"private folders not committed",
            EXIT_VOLUME,
            status,
        ));
    }
    if let Some(status) = refused {
        return Err(Refusal::Accounts(status));
    }
    Line::new()
        .text(b"ardoised: serving ")
        .decimal(u64::try_from(table.len()).unwrap_or(u64::MAX))
        .text(b" clients of the table, private folders under prive/")
        .say();
    Ok(())
}

fn grant_status(e: GrantError) -> Status {
    match e {
        GrantError::Root(status) => status,
        GrantError::Full | GrantError::Taken => Status::Denied,
    }
}

/// Dit au journal le compte d'un client : ce qu'il tient, son quota.
fn say_account(accounted: &Accounted<'_>) {
    let line = Line::new()
        .text(b"ardoised: quota of ")
        .text(accounted.name);
    let account = match &accounted.result {
        Ok(account) => account,
        Err(Status::Locked) => {
            line.text(b" applied once unlocked, no access to data until then")
                .say();
            return;
        }
        Err(status) => {
            line.text(b" not applied, FAILED status ")
                .decimal(status.code())
                .text(b", its clients get no access to data")
                .say();
            // Le dossier vide d'un compte refusé est retiré, et refait
            // neuf à l'admission suivante : sans cette ligne, rien ne
            // dirait qu'un dossier a disparu (troisième relecture de la
            // 0.21.8, m5). Un dossier vidé hors ligne se voit ainsi.
            if accounted.withdrawn {
                Line::new()
                    .text(b"ardoised: empty folder of refused account ")
                    .text(accounted.name)
                    .text(b" REMOVED, made anew at the next admission; if it held files, they were removed offline")
                    .say();
            }
            return;
        }
    };
    let line = line
        .text(b": ")
        .decimal(account.bytes / 1024)
        .text(b" KiB of ")
        .decimal(accounted.quota.bytes / 1024)
        .text(b" KiB, ")
        .decimal(account.objects)
        .text(b" of ")
        .decimal(accounted.quota.objects)
        .text(b" files");
    let line = if accounted.guarded {
        line.text(b", room kept")
    } else {
        line
    };
    if account.over {
        line.text(b", over quota, nothing more enters").say();
    } else {
        line.say();
    }
}

/// Une ligne de journal par étape de l'activation (0.21.2), écrite une
/// fois l'étape vidée sur la partition : ni secret ni longueur de phrase,
/// seulement le rang et le nom de l'étape.
#[cfg(feature = "partition")]
fn activation_step(step: ardoise_core::Activation) {
    let rank = ardoise_core::Activation::ALL
        .iter()
        .position(|s| *s == step)
        .unwrap_or(0);
    Line::new()
        .text(b"ardoised: activation step ")
        .decimal(u64::try_from(rank).unwrap_or(0).saturating_add(1))
        .text(b"/5 ")
        .text(step.name().as_bytes())
        .text(b" done")
        .say();
    #[cfg(feature = "essai-coupure")]
    cut::stop_at(step);
}

#[cfg(feature = "essai-coupure")]
mod cut {
    //! Pour les scénarios de coupure de l'assemblage : le service s'arrête
    //! pour de bon après l'étape nommée à la construction
    //! (`ARDOISE_COUPE_ACTIVATION`, un nom de [`ardoise_core::Activation`]),
    //! et la machine se coupe alors exactement entre deux étapes.

    use core::sync::atomic::AtomicU32;

    /// Marque lue par les contrôles d'une archive : ce binaire s'arrête
    /// au milieu d'une activation, il n'est pas à livrer.
    #[used]
    static TEST_BUILD: [u8; 42] = *b"ARDOISE-TEST-BUILD: ardoised essai-coupure";

    /// L'étape après laquelle s'arrêter, obligatoire avec la fonction.
    const STOP: &str = env!("ARDOISE_COUPE_ACTIVATION");

    pub fn stop_at(step: ardoise_core::Activation) {
        if step.name() != STOP {
            return;
        }
        super::say(b"ardoised: stopped after this activation step (test build), cut now\n");
        let never = AtomicU32::new(0);
        loop {
            let _ = basalte_sys::futex_wait(&never, 0, u64::MAX);
        }
    }
}

#[cfg(feature = "essai-mort")]
mod death {
    //! Pour le scénario de relance : le service meurt une fois, à la
    //! première demande de métadonnées du chemin `essai-mort`.

    /// Marque lue par les contrôles d'une archive : ce binaire meurt sur
    /// commande, il n'est pas à livrer.
    #[used]
    static TEST_BUILD: [u8; 39] = *b"ARDOISE-TEST-BUILD: ardoised essai-mort";

    pub fn check(words: [u64; 4], data: &[u8], restarts: u64) {
        // Datée ou non (mot 2, 0.20.0) : le client d'aujourd'hui demande
        // toujours les dates.
        let stat = matches!(words, [7, 0, 0 | 1, 0]);
        if restarts == 0 && stat && data == b"essai-mort" {
            super::fail(b"killed by the scenario", 7);
        }
    }
}

// Le point d'entrée que `basalte-sys` appelle doit garder son nom, et le
// tampon de messages se prend au mot de départ : ce sont les deux seuls
// `unsafe` du service.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn basalte_main(word: u64, _: u64) -> ! {
    // SAFETY: `word` est le mot de départ donné par `init` à ce fil, le
    // fil initial ; aucun autre `Buffer` n'est construit.
    let Some(buffer) = (unsafe { Buffer::new(word) }) else {
        fail(b"no message buffer", EXIT_KERNEL)
    };
    #[cfg(feature = "essai-mort")]
    let restarts = basalte_manifest::StartWord::decode(word).restarts;

    // L'heure UTC que Basalte tient du chargeur (genre 1) ; sans elle, 0 :
    // les dates écrites sont inconnues, jamais inventées (0.20.0).
    let now = clock_now(1).unwrap_or(0);
    if now == 0 {
        say(b"ardoised: no UTC time, dates written are unknown\n");
    }
    let buffer = core::cell::RefCell::new(buffer);
    #[cfg(not(feature = "partition"))]
    let mut server = {
        let server = memory::volume(now);
        Line::new()
            .text(b"ardoised: memory volume of ")
            .decimal(memory::VOLUME_BLOCKS.saturating_mul(4))
            .text(b" KiB formatted, nothing survives a restart")
            .say();
        server
    };
    #[cfg(feature = "partition")]
    let mut server = {
        let options = WriteOptions {
            allow_volatile: false,
            max_pending: PENDING_BYTES,
        };
        let mut writer = partition::volume(&buffer, now, options);
        let entropy = alloc::boxed::Box::new(HardwareEntropy { last: 0 });
        if writer.set_entropy(entropy).is_ok() {
            say(b"ardoised: hardware random ready, private folders can be encrypted\n");
        } else {
            say(b"ardoised: no hardware random, nothing encrypted can be written\n");
        }
        Server::new(
            ArdoiseVolume::new(writer)
                .watching_activation(activation_step)
                .formatting_onto(partition::system),
        )
    };
    match admit(&mut server, now) {
        Ok(()) => {}
        Err(Refusal::Fatal(why, code, _)) => fail(why, code),
        // Les autres clients, et le client des clés, sont servis.
        Err(Refusal::Accounts(_)) => {}
    }

    #[cfg(feature = "essai-mort")]
    let spy = |words: [u64; 4], data: &[u8]| death::check(words, data, restarts);
    #[cfg(not(feature = "essai-mort"))]
    let spy = |_: [u64; 4], _: &[u8]| {};
    let readmit = |server: &mut Server<_>, why: Readmission| {
        say(match why {
            Readmission::Reformatted => {
                b"ardoised: volume reformatted encrypted, clients admitted again\n".as_slice()
            }
            Readmission::Unlocked => b"ardoised: volume unlocked, clients admitted again\n",
        });
        let now = clock_now(1).unwrap_or(0);
        // Faite avant la réponse à l'activation ou au déverrouillage : un
        // échec est dit au client des clés, jamais un succès suivi d'un
        // arrêt (0.21.4), et au journal après la ligne d'admission.
        admit(server, now).map_err(|refusal| {
            let (error, status) = match refusal {
                // Rien de validé : aucun client n'a plus de droit, le
                // volume est reverrouillé (`Server::readmitted`).
                Refusal::Fatal(why, _, status) => {
                    Line::new().text(b"ardoised: FAILED ").text(why).say();
                    match server.give_up() {
                        Ok(()) => Line::new()
                            .text(b"ardoised: volume locked again, no client has access to data")
                            .say(),
                        Err(e) => Line::new()
                            .text(b"ardoised: volume NOT locked again, status ")
                            .decimal(e.code())
                            .text(b", still unlocked, no client has access to data")
                            .say(),
                    }
                    (ReadmitError::Fatal(status), status)
                }
                Refusal::Accounts(status) => (ReadmitError::Accounts(status), status),
            };
            Line::new()
                .text(b"ardoised: clients not all admitted again, status ")
                .decimal(status.code())
                .say();
            error
        })
    };
    serve_derivable(b"ardoised", ENDPOINT, &buffer, &mut server, spy, readmit)
}
