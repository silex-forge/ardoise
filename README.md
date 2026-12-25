# Ardoise

**Le système de fichiers de Silex : chaque bloc vérifié, chaque coupure
survécue, chaque image traitée en ennemie.**

Ardoise est le système de fichiers du système d'exploitation
[Silex](https://github.com/silex-forge/silex), un micro-noyau à capacités écrit
en Rust. Elle range tout l'arbre en **copie sur écriture** : rien n'est
jamais réécrit en place, sauf le superbloc ; un volume est toujours dans
une génération validée, l'ancienne ou la nouvelle, jamais entre les deux.
Pas de journal à rejouer, pas de `fsck` après une coupure.

L'ardoise est la pierre sur laquelle on écrit, et elle se délite en
feuillets : les instantanés, que le format prépare dès sa première version.

## Ce qu'elle reprend, ce qu'elle écarte

Ardoise n'invente presque rien : elle choisit dans quarante ans de
systèmes de fichiers, et dit pourquoi
([conception, section 3](docs/design/conception.md#3-idées-reprises-de-lexistant)).

| Idée | Vient de | Dans Ardoise |
|---|---|---|
| Copie sur écriture de tout l'arbre | ZFS, btrfs | **oui** : la cohérence après coupure par construction |
| Somme dans le **pointeur parent** | ZFS | **oui** : une écriture déchirée, perdue ou mal dirigée se voit, CRC32C partout |
| Génération de naissance dans chaque pointeur | ZFS (« birth txg ») | **oui** : instantanés et `scrub` incrémental possibles sans changer le format |
| Étendues | ext4, XFS | **oui**, de 16 blocs au plus, chacune avec sa somme |
| Superblocs multiples | ext4, btrfs | **oui** : deux cases alternées et leurs miroirs en fin de volume |
| Données courtes dans le nœud | ext4 (`inline_data`), btrfs | **oui**, jusqu'à 3 072 octets |
| Réserve d'espace | btrfs, ext4 | **oui** : 2 %, et un plancher des libérations fermé à tous, domaine système compris, pour qu'une suppression passe toujours |
| Quotas par projet | XFS, btrfs | **oui**, en *domaines* comptés exactement au bloc, et en fichiers (0.18.0) ; un quota par client d'`ardoised`, la place des dossiers privés gardée |
| Journal | ext3/4, XFS | **non** : la copie sur écriture le rend inutile |
| Clés de dossier hachées | ext4 (`htree`), btrfs | **non** : la clé est le nom lui-même, aucune collision fabriquée |
| Déduplication | ZFS | **non** : sa table coûte trop de mémoire pour ce qu'elle rend |
| Liens physiques et symboliques | Unix | **non** : une poignée de dossier confine par construction |
| `.` et `..` côté serveur | Unix | **non** : aucun chemin ne remonte |

## Écrire sans jamais casser

`FsWriter` garde la génération validée et, par-dessus, les modifications en
mémoire. `sync` écrit les blocs neufs dans l'espace libre, vide, écrit le
superbloc et son miroir, vide : avant, le disque porte l'ancienne
génération ; après, la nouvelle. Un lot (`apply`) passe en entier ou pas du
tout. Chaque opération compte ses blocs, métadonnées comprises, dans le
**domaine** de son dossier et refuse sans effet au-delà du quota. Au
premier échec d'écriture ou de vidage, le volume passe en lecture seule ;
si c'est le dernier vidage d'une validation qui échoue, rien n'est promis
sur celle des deux générations que le disque porte : l'appelant reçoit
l'erreur, le prochain montage dira l'ancienne ou la nouvelle, jamais un
mélange.
Ce n'est pas affirmé, c'est essayé : `ardoise-sim` coupe le courant après
chaque écriture et chaque vidage et énumère ce que son modèle de disque
peut laisser — pertes, réordonnancements entre deux vidages, et
déchirures en **préfixe** (les premiers secteurs de 512 octets d'un bloc
neufs, les suivants anciens ; un disque qui déchirerait autrement n'est
pas énuméré)
([conception, 6](docs/design/conception.md#6-cohérence-après-coupure)).

## Une image est une entrée hostile

Une somme juste n'authentifie rien : n'importe qui peut fabriquer une
image dont les sommes concordent. Ardoise vérifie donc **chaque** champ,
borne chaque descente par un niveau qui décroît strictement, débite chaque
lecture d'un budget, et n'alloue jamais en proportion d'une valeur lue.
Le banc `ardoise-fuzz` mute les champs d'images saines (sommes
recalculées pour atteindre les contrôles profonds) et exige : jamais de
panique, travail et mémoire bornés, toute mutation d'un champ strict
détectée.

Chaque bloc de métadonnées dit **où** il est (sa position ou son objet,
dans son en-tête) : un bloc partagé entre deux endroits est refusé dès la
lecture. `check` marque chaque bloc avant de le lire et ne lit jamais plus
de 2 N + 4 096 blocs ; sa mémoire est comptée, bornée et annoncée (de
l'ordre d'un bit par bloc, plus une fiche par objet). La somme CRC32C
détecte les erreurs, elle n'authentifie rien : c'est écrit
([conception, 5.14](docs/design/conception.md#514-ce-que-la-somme-promet-et-ce-quelle-ne-promet-pas)).

## État, honnêtement

**0.22.0 — Ce que l'audit a trouvé de moyen (constats A5 à A11 de l'audit du 2026-12-24 et suites de trois relectures indépendantes, chacun rejoué par un essai ; un volume de la 0.21.x se monte tel quel, aucune migration ; le format gagne une marque d'effacement en cours, qu'aucun volume fini ne porte ; le protocole gagne le statut `Unsettled` et un mot dans la réponse des deux opérations de clés) : après une rotation ou un changement de phrase, l'ancienne table des clés puis les autres blocs libérés sont mis à zéro et le superbloc d'avant est remplacé — l'ancienne phrase rouvrait tout à qui abîmait le superbloc neuf ; une réussite n'est annoncée que si l'ancien secret n'ouvre plus rien, sinon la réponse dit « faite, ancien secret non effacé » (repris au démarrage suivant) ou « issue incertaine » (garder l'ancien et le nouveau ; une rotation rend quand même sa clé de secours neuve), au client et au journal ; plusieurs opérations de suite ne laissent aucune copie d'une table remplacée, et la reprise au démarrage rend la génération neuve sûre avant d'effacer l'ancienne ; client et service doivent être de la même version ; sur un SSD les anciennes cellules peuvent survivre, dit sans détour dans la note du chiffrement ; une partition étrangère est refusée en quelques lectures, et une partition sans signature n'est formatée qu'après la recherche de la marque d'Ardoise en tête de chacun de ses secteurs (un volume plus petit que sa partition, ses deux premiers blocs perdus, était reformaté) ; une activation du chiffrement coupée laisse une partition que le démarrage suivant reprend, même agrandie ; le renommage reconnaît un cycle de parents forgés en le parcourant ; chaque client a sa réserve de 16 poignées dérivées et la poignée privée redemandée remplace la précédente ; un arbre supprimé est vidé par parts de 64 pas, une par demande servie, chaque arbre à son tour et quatre en attente par client : la réponse vient tout de suite, l'espace revient au fil des demandes ; les noms `.~sfs-…` sont réservés au service et refusés à tout client (un fichier d'avant qui en porte un reste accessible) ; Grès 0.7.0 épinglé à la place de la 0.5.0 (mêmes trois briques, l'assemblage n'admet qu'une révision de Grès). 0.21.8 — Chaque dossier privé à son client (suites de la relecture indépendante de la 0.21.7, sans changement de format ni de protocole) : le compte d'un volume chiffré est à son propriétaire (écrit dans le domaine, lié à sa clé) et le dossier du haut de chaque compte est lié par son nonce au nom de qui il sert, de sorte qu'échanger hors ligne deux entrées du dossier clair `prive` ne donne plus à une application le dossier d'une autre (les comptes d'avant la 0.21.8 ne sont pas liés, jusqu'au reformatage) ; un dossier aux noms scellés non vide ne change plus de domaine (ses noms devenaient illisibles) ; un volume dont le drapeau « chiffré » a été retiré alors qu'un domaine chiffre n'est plus servi (un volume entièrement remplacé par un volume en clair l'est toujours : dit) ; une horloge nulle n'est plus une époque. 0.21.7 — Ce que l'audit a trouvé de grave (audit de sécurité indépendant du 2026-12-24, quatre constats rejoués puis corrigés, sans changement de format ni de protocole) : un fichier chiffré dont le nœud est réécrit « en clair » disque éteint n'est plus lu ni réécrit en clair (chaque entrée de dossier suivie est confrontée au nœud qu'elle désigne : genre, parent, et sous des noms scellés même domaine et scellé ; l'écrivain refuse tout objet dont le chiffrement contredit son domaine) ; une poignée dérivée d'avant une relance d'`ardoised` ne désigne plus rien (étiquettes à partir de l'époque du processus, poignées d'avant coupées au démarrage ; la part du noyau et d'`init` reste à faire hors d'Ardoise, et aucun scénario QEMU ne le rejoue) ; un dossier qui se contient ou un sous-dossier à plusieurs noms ne fait plus tourner le service sans fin ; une application n'occupe plus les sessions des autres. 0.21.6 — Verrouillé, rien ne reste en mémoire : le verrouillage détruit le trousseau (clé maîtresse et clés de domaine, des `Key32` d'Onyx effacés à leur destruction), le moteur n'a aucun cache de clair, et l'allocateur d'`ardoised` efface chaque bloc avant de le rendre (`WipeOnFree`) ; un verrouillage au milieu d'une écriture garde ce qui avait été accepté, refuse la suite, et le fichier se relit juste. 0.21.5 — Rien ne reste du secret chez le client : le client d'`ardoise-proto` efface ses tampons d'envoi et de réception après chaque demande à secret (déverrouiller, activer, changer la phrase, tourner), sur tous les chemins, et à la demande (`Client::wipe_buffers`) ; une seule fonction d'effacement (`ardoise_proto::wipe`, écritures volatiles et barrière du compilateur) pour le client et le service ; la clé de secours tirée par le moteur reste dans un `Key32` d'Onyx jusqu'au retour ; une mémoire d'Argon2id refusée donne `Limit`, sans rien écrire ni changer l'état des clés. 0.21.4 — Rien en clair sur un volume chiffré, quelle que soit la coupure (suites d'une relecture de sécurité de la 0.21.3, jamais publiée) : un client n'a de droit sur des données qu'une fois ses dossiers vérifiés dans leur compte ; sur un volume chiffré, sans clé ou sans aléa, aucun dossier de client n'est fait (il le serait en clair), le compte dit pourquoi (`Locked` attend le déverrouillage, tout autre échec refuse) et un dossier vide dont le compte échoue est retiré ; l'activation ne fait plus `home` en clair avant la réadmission ; le déverrouillage n'est répondu qu'après la réadmission, son échec dit au client des clés ; essai de coupure après chacun des vidages de l'activation et de la réadmission, avec et sans aléa, qui cherche un motif de chaque client dans l'image brute ; CI épinglée par SHA sur Ubuntu 24.04 ; images ext4 d'essai mises en place par renommage d'un lien. 0.21.3 (jamais publiée) — Servie après toute coupure : une activation coupée après la construction du volume neuf laissait une partition sans `home` que plus aucun démarrage ne servait ; l'admission fait désormais ce qui manque (sur un volume verrouillé, après le déverrouillage), le volume reformaté porte `system/version`, une image de `mkfs --chiffre` reçoit ses quotas au déverrouillage, le contrôle du point d'arrêt d'essai tourne dans la CI, et la fabrication des images ext4 des essais est sûre entre processus. 0.21.2 — Un manifeste des dépendances : Grès 0.5.0 épinglé par SHA (et non plus par étiquette, ce qui faisait lier deux copies de `gres-gpt` à l'assemblage), `dependances.toml` déclare Onyx, Grès, Basalte et Quartz, et `gres-dependances verifier` le recoupe avec les `Cargo.toml`, les verrous et les `*.rev` dans la porte et la CI. Pour l'assemblage : l'activation se journalise étape par étape (cinq, sans secret), une construction d'essai d'`ardoised` s'arrête après l'étape choisie pour qu'un scénario coupe exactement là (jamais dans un binaire de version, vérifié par la porte), et le besoin mémoire d'Argon2id est mesuré. 0.21.1 — Ce que la relecture du chiffrement a trouvé : l'activation (reformatage chiffré) tire tout son aléa, Argon2id compris, avant d'effacer quoi que ce soit (sans aléa : `NoEntropy`, image identique à l'octet) ; coupée à n'importe quel événement, elle laisse l'ancien volume à sa dernière génération, une partition vierge reformatée en clair, le volume neuf en clair, ou le volume neuf chiffré, jamais une partition refusée (essai de coupures d'`ardoise-sim` avec la décision de `claim`, qui a trouvé deux défauts corrigés : superblocs effacés en un lot, construction sans vidage de l'arbre) ; phrase et clé de secours effacées des tampons du service et de sa boucle après chaque demande de clés, et ce qui n'est pas prouvé est écrit ; une lecture refusée en route ne laisse rien dans le tampon ; pas de réactivation sur place (le protocole la refuse : la note dit comment rendre la partition vierge) ; l'égalité d'un même nom dans un même dossier, au fil des générations, est écrite comme visible. 0.21.0 — Les noms sous clé, et deux demandes de l'explorateur : sur un volume chiffré, `home` (avec le dossier privé du bureau) l'est aussi, et les noms des dossiers chiffrés sont scellés (hachage à clé de 16 octets pour la recherche, puis XChaCha20-Poly1305 à nonce rangé, liés au dossier, à l'objet et au genre ; 88 à 312 octets par nom). Déverrouillé, rien ne change pour un client, sauf l'ordre d'un listage (celui des hachages : le tri revient à l'affichage) ; verrouillé, un dossier chiffré ne rend aucun nom (`Locked`). Restent visibles sans clé : la forme, le nombre d'entrées, les tailles, les dates (en clair, choix motivé dans la note, §13) et la longueur des noms à 32 octets près ; le retour arrière hors ligne reste accepté. Un volume chiffré d'avant garde `home` et ses noms en clair (pas de réactivation sur place : partition à rendre vierge hors de Silex, note §13.4). Supprimer un arbre (demande 24) le fait disparaître d'un coup, renommé sous un nom tu, puis vidé par le service ; une coupure laisse un reste tu, fini au listage suivant. La version d'un dossier (demande 25) change à chaque modification de ses entrées : un explorateur se rafraîchit sans relire. Aucune capacité nouvelle de Basalte. 0.20.0 — Gros fichiers et dates : un client écrit un fichier par blocs, à un décalage, sous un nom d'à côté tu dans les listages, validé en route, puis l'installe sous son nom final par un renommage atomique (`Client::stage`, `install`, `abandon`) : après une coupure de courant, le nom final est l'ancien contenu entier ou le nouveau entier, jamais un début (toutes les coupures, par le vrai client et le vrai service). Le service copie lui-même d'un fichier à l'autre (demande 23, 1 Mio par appel au lieu de 8 192 messages ; avancement : le décalage du client ; annuler : cesser d'appeler). Chaque fichier et dossier porte sa création et sa modification, en heure UTC de Basalte (`clock_now(1)`), rendues par `stat` et le listage ; sans heure UTC, « inconnue », jamais inventée ; les volumes d'avant se montent tels quels, leurs anciennes heures rendues inconnues (format : drapeau de nœud `DATED` sous le bit incompatible 1). L'espace libre et le quota du client s'interrogent (demande 22). Le chargement d'un gros fichier lit chaque nœud de son arbre d'étendues une fois (avant : une descente par étendue, qui butait sur la borne d'`ardoised` dès quelques dizaines de Mio). Limite réelle : 16 Tio par fichier dans le format ; un fichier se modifie jusqu'à environ 5 Gio sous les 4 Mio de mémoire en attente d'`ardoised`, 85 Gio sous l'outil `ardoise` ; 4 Gio écrits, vérifiés et relus à l'octet sur l'hôte. Prouvé sous QEMU, avec et sans KVM (scénario `fichiers` : 2 Mio écrits à côté, installés, copiés par le service en 3 appels, espace suivi, dates UTC connues). 0.19.0 — Les dossiers privés sous clé : une fois le chiffrement activé par le client des clés de la table (`+cles`, le bureau), la partition d'essai est reformatée (chaque bloc remis à zéro) en volume chiffré neuf, et les fichiers des dossiers privés des clients `prive` (dont `prive/reseau/.reseau`) sont chiffrés et authentifiés, étendue par étendue (XChaCha20-Poly1305 d'Onyx, nonce de 24 octets tiré de l'aléa à chaque écriture), sous une clé maîtresse que seule la phrase (Argon2id, 64 Mio) ou la clé de secours, montrée une fois, ouvre. Verrouillé, `ardoised` sert ce qui est en clair et refuse le contenu chiffré (`Locked`) ; une étendue modifiée ou déplacée est refusée (`Integrity`). Phrase changée et clé maîtresse tournée en une génération, sous coupure de courant comprise. L'aléa vient de l'instruction du processeur, filtré puis passé au générateur d'Onyx. Prouvé sur l'hôte (quatorze essais de la note, coupures, fuzzing, lecteur indépendant) et sous QEMU, avec et sans KVM (scénario `chiffre`). En clair encore : `home`, le dossier privé d'un client `partage`, les noms et la forme ; rien sur matériel réel. 0.18.0 — Un quota par client : chaque client de la table d'`ardoised` a un quota d'octets et de fichiers (`rang:nom:espace:quota[:fichiers]`, quota `<taille>/<nombre>`, obligatoire). Le dossier privé d'un client `prive` est un compte à lui, sa place gardée : un client qui remplit le volume (le bureau) s'arrête avant elle, et `reseau` ou `reglagesd` enregistrent encore ; `home` et les dossiers privés des clients `partage` forment un compte commun. Au-delà : `QuotaExceeded`, sans effet. Le compte est un domaine du cœur, qui compte désormais aussi ses fichiers et dossiers (format : enregistrement de domaine, octets 40..56, bit 0 des fonctions compatibles en lecture seule) : écrit dans la même génération que ce qu'il compte, il survit à l'arrêt et à la coupure, `check` le recompte, et il suit l'arbre (fichier ouvert supprimé, renommages, troncatures, remplacements : rien ne le fausse). Un volume d'avant est repris dans les comptes au premier démarrage, coupure comprise. Prouvé sur l'hôte et sous QEMU, avec et sans KVM (scénario `prive` : le bureau remplit le volume, `reseau` écrit encore 96 Kio trois fois, refusé à 320 Kio et au 9e fichier ; rouge sans la place gardée). Basalte 0.28.0 épinglé. 0.17.0 — Un dossier privé par service : `ardoised` lit une table des clients que l'assemblage lui donne à la construction (`ARDOISE_CLIENTS`) et associe à chaque client d'`init`, reconnu à l'étiquette de sa poignée (son rang dans le manifeste, posé par `init`, qu'il ne peut pas changer), un nom et un espace. Chacun a son dossier `prive/<nom>`, que nul autre n'atteint, ni par `..`, ni par un chemin absolu, ni par un lien, ni par une poignée dérivée ; `partage` reçoit `home` et son dossier privé par une poignée (demande 15, nouvelle) ; `prive` n'a que son dossier, comme racine ; un rang absent de la table est refusé. Les fichiers qu'un service rangeait dans `home` en sont repris par un renommage, jamais par-dessus un fichier déjà là. Sans table, rien ne change. Prouvé sous QEMU, avec et sans KVM (scénario `prive`). Les fichiers d'un dossier privé restent en clair sur le volume : leur chiffrement viendra avec Obsidienne et Onyx. 0.16.1 — Les poignées dérivées sans relais : `ardoised` reçoit du manifeste de quoi étiqueter sur son propre point de réception (`receive+tag`, Basalte 0.14.0, jamais `MANAGE`) ; le second fil qui relayait le point de réception d'`init` est retiré, et une demande d'un client d'`init` fait un aller-retour de moins (4,4 µs au lieu de 7,0 sous KVM, 32 au lieu de 63 sans KVM). 0.16.0 — Des poignées bornées à un dossier, qu'un client donne à ses enfants : un client d'`ardoised` dérive de sa poignée une poignée limitée à l'un de ses dossiers, en lecture seule s'il le veut (jamais l'inverse), et la transmet ; elle ne voit que ce dossier, aucun chemin n'en sort (`..`, chemins absolus, liens, renommage vers le haut), elle ne dérive jamais plus large qu'elle, et y renoncer la retire partout, copies et descendantes comprises. Prouvé sous QEMU, avec et sans KVM : un enfant lancé avec la seule poignée de `/Documents` (Basalte 0.13.0, espace de noms) n'y voit et n'y touche que `/Documents`. 0.15.0 — Le volume Ardoise sur un disque, sous QEMU : construit avec `partition`, `ardoised` pose son volume dans la partition d'essai `silex-essai`, que lui sert le relais d'écriture de Quartz (0.20.0), borné à cette partition, en blocs relatifs ; il ne reçoit que ce relais, jamais le pilote. Partition vierge → formatée ; volume Ardoise → monté ; tout le reste → refusé sans une écriture. Prouvé sous QEMU, avec et sans KVM : fichier écrit, machine éteinte, relu à l'octet au redémarrage ; machine tuée au milieu d'écritures, volume remonté entier, vérifié sur l'hôte ; partition ext4 ou d'un autre type refusée, disque inchangé à l'octet ; hors de la partition, rien ne bouge. Rien sur un disque réel. 0.14.1 — L'intégration continue remise au vert : la borne de mémoire des modifications en attente se mesure par un allocateur qui compte ce que tient l'essai, et non plus par la mémoire résidente du processus, que les essais voisins faussaient ; Miri d'`ardoise-core` en deux tranches, essais les plus lents allégés sous Miri seulement. 0.14.0 — La table GPT est lue par `gres-gpt`, la brique commune de Silex (Grès v0.4.1), à la place d'`ardoise-gpt`, retirée ; les essais prennent le générateur et la somme de Grès. `ext4d` lit un vrai disque, sous QEMU : le pilote NVMe de Quartz et son relais de lecture seule servent le disque, `ext4d` y trouve la partition ext4 par la table GPT, la monte et la sert, sans rien pouvoir écrire (il ne sait émettre que décrire, confier sa mémoire et lire) ; un volume mal éteint ou au superbloc absurde est refusé, des inodes absurdes donnent des refus typés, la mort du pilote pendant une lecture ne se voit pas, et l'image du disque est retrouvée inchangée à l'octet. Mort d'une panique alors que le relais tient sa mémoire, `ext4d` est relancé et sert de nouveau (Basalte 0.11.0). Rien de cela n'a tourné sur un disque réel ; Basalte 0.11.0 et Quartz 0.19.1, épinglés, sont publiés. `ardoise-proto` se construit comme dépendance de `std` (pour `std::fs` de Pyrite). Le volume Ardoise, lui, reste en mémoire : écrire sur disque demande un droit qui n'est pas accordé. Un client remplace le contenu d'un fichier d'un coup (`Client::replace` : l'ancien contenu, ou le nouveau en entier, jamais un fichier vidé par une écriture refusée en route) ; le service tait dans les listes les fichiers d'à côté de ces remplacements (`.~sfs`, nom réservé) et retire ceux que plus personne ne tient. Ardoise lit aussi le disque d'un autre : `ardoise-ext4`, lecteur ext4 en lecture seule (aucune écriture possible par son type, journal jamais rejoué : un volume qui en a besoin est refusé), et la table GPT (par `gres-gpt`), servis par le même protocole de fichiers. Ardoise tourne dans Silex : `ardoised`, processus isolé sur Basalte, formate un volume en mémoire et sert par messages un client isolé qui liste, lit, crée, écrit, renomme, supprime et valide dans le seul sous-arbre qu'il reçoit ; tué, le service est relancé par `init` (deux scénarios QEMU). Le volume est en mémoire : rien ne survit à l'arrêt ni à la mort du service, faute de pilote de disque. Sur matériel réel : `ardoised` a été vu tourner dans Silex 0.22.0 sur un portable du commerce, seule machine essayée (un dossier et un fichier créés depuis l'explorateur, dans le volume en mémoire) ; aucun disque réel n'a été lu ni écrit, et `ext4d` n'y a pas été essayé. Les services écrivent par leur journal (`caps = [log]`) et les scénarios tournent sur un noyau livré. Jalon A.2 clos ; de la relecture n° 2 restent S1 (allocation sur un grand volume fragmenté : analysée, ni mesurée ni corrigée) et la campagne de mutations de `write.rs`, jamais lancée ; celles d'`ardoise-ext4` et d'`ardoise-disk` sont menées à terme, sans manqué ; M3, M4 et S3 sont des limites, dites plus bas. Ce qui n'est pas prouvé est dit ci-dessous.** Seconde relecture (N1, N2, n1 à n4) et restes de la première (m4, m5, m7) traités dans la même version : le propriétaire d'un compte vient du nom du client et non de son rang dans le manifeste ; un volume activé depuis la 0.21.8 porte, dans la version de sa clé maîtresse, la marque authentifiée « comptes liés », et un compte sans propriétaire y est refusé ; **un volume activé avant reste lisible sans migration mais ses comptes ne sont pas liés tant qu'il n'est pas reformaté avec une phrase nouvelle** (l'ancienne image remise s'ouvrirait sous l'ancienne phrase ; le service le dit à son journal) ; `home` et `prive` ne sont pas des noms de client ; `ardoise libere` rend l'objet qu'un `detache` a laissé orphelin ; un client qui change d'espace n'entraîne plus les autres ; `ardoise detache` retire hors ligne une entrée refusée ; le lecteur seul verrouillé refuse un fichier en clair d'un domaine qui chiffre.

| Fait | Pas encore |
|---|---|
| format v2 à l'octet (`ardoise-format`), décodeurs stricts, bits de fonctionnalité | la campagne de mutations de `write.rs` rejouée d'un bout à l'autre après ses corrections (seules les fonctions qui avaient un manqué l'ont été) ; un allocateur qui ne ralentit pas sur un volume en miettes (mesuré, pas corrigé) |
| montage sur quatre copies du superbloc, lecture vérifiée sous budget | cache des blocs et des dossiers (A.3) |
| construction d'image hors ligne en flux (`mkfs`), vérification complète en flux (`check`) | service `fs` sur Silex (A.4, A.5) |
| **écriture** (`FsWriter`) : création, écriture, troncature, suppression, renommage remplaçant, lots atomiques (`apply`), validation d'une génération, lecture seule au premier échec | instantanés (A.6) |
| **domaines et quotas** appliqués à l'écriture, métadonnées comprises ; réserve fermée aux autres domaines ; **plancher des libérations** : sur un volume rempli jusqu'au refus, par quelque domaine que ce soit, la suppression d'un fichier ou sa troncature à zéro, validée seule, passe toujours | redondance des données : `scrub` signale une étendue abîmée, il ne la répare pas |
| **coupures de courant** : pour chaque opération suivie d'une validation, tous les états que le modèle de disque peut laisser (pertes, réordonnancements, déchirures en préfixe de secteurs de 512 octets) sont énumérés ; chacun se monte, passe `check`, et vaut l'état d'avant ou celui d'après | modification en place d'un grand fichier sans recharger sa liste d'étendues ; allocateur qui évite la fragmentation |
| fuzzing d'images hostiles et de l'écriture (contre le modèle de référence, qui juge aussi les refus de place, de quota et de mémoire, et sur images mutées), mutations du format, de la lecture, de la validation (`commit.rs`, `scrub.rs`, `tree.rs`) et de l'écriture (`write.rs`), Miri | CRC32C matériel |
| **protocole de fichiers `SFS1`** ([description mot par mot](docs/design/protocole-fichiers.md)) : messages encodés et décodés strictement, client sans allocation qui tient le service pour hostile (`ardoise-proto`) ; serveur générique sur un trait `Volume`, clients confinés à leur sous-arbre, poignées bornées, refus typés et sans effet (`ardoise-serve`) ; essayés sur l'hôte par un transport en mémoire, mutations : 257 détectées, 1 équivalente | la mémoire partagée pour les grandes lectures, les poignées de dossier transmissibles |
| **`ardoised` sur Basalte** (`services/`) : processus qui ne reçoit que son point de réception, volume de 8 Mio en mémoire formaté au démarrage avec des fichiers d'accueil, `system` à personne ; scénarios QEMU `fichiers` et `mort`, vus rouges sous quatre défauts du service | matériel réel |
| **dossiers privés** (0.17.0) : table des clients donnée à la construction (`ARDOISE_CLIENTS`, rang:nom:espace:quota[:fichiers] depuis 0.18.0), lue strictement (refusée entière au moindre doute, le service s'arrête sans rien servir) ; `prive/<nom>` par client, fait s'il manque ; `home` aux seuls clients `partage`, refus à tout rang absent ; demande 15 (poignée sur son dossier privé, jamais pour une poignée dérivée) ; reprise de fichiers de `home` par renommage, jamais par-dessus ; un chemin ne descend que dans un dossier (un lien n'est jamais traversé, même d'un volume qui le résoudrait) ; essais de l'hôte par chaque voie (`..`, chemin absolu, nom, lien, poignée dérivée, renommage, étiquette inconnue ou forgée), scénario QEMU `prive` avec trois clients, vu rouge avec un `ardoised` sans table | `ardoised` lit les fichiers privés en clair une fois déverrouillé (chiffrement au repos depuis 0.19.0, ligne suivante) ; la table suit le manifeste à la construction (réordonné sans refaire la table, les rangs désignent d'autres services) ; `+give` sur `endpoint:fs` donne l'identité, dossier privé compris |
| **explorateur** (0.21.0, [protocole](docs/design/protocole-fichiers.md)) : suppression d'un arbre d'un coup (demande 24 : renommé sous un nom tu `.~sfs-…`, réservé au service et refusé à tout client, puis vidé par parts ; reste d'une coupure fini au listage suivant) ; version d'un dossier (demande 25 : un nombre en mémoire, qui change à chaque modification de ses entrées) | flux d'événements (inutile tant qu'une version interrogée suffit) |
| **gros fichiers, copie, dates, espace** (0.20.0, [conception 5.9.1 et 6.1.1](docs/design/conception.md#611-gros-fichiers-0200), [protocole](docs/design/protocole-fichiers.md)) : écriture par blocs sous un nom d'à côté et installation atomique (`stage`, `install`, `abandon`), copie côté service (demande 23), espace et quota (demande 22), création et modification UTC (`DATED`, bit incompatible 1, 0 = inconnue, migration paresseuse), arbre d'étendues lu une fois ; essais : coupures au milieu d'une grosse écriture (`ardoise-sim`), fuzzing `blocs`, 4 Gio sur l'hôte, scénario QEMU `fichiers` avec et sans KVM | pas de date d'accès, ni de propriétaire, droits, type MIME, attributs étendus, suppression récursive atomique ou surveillance de dossier ; pas de partage d'étendues (reflink) ; retouche d'un fichier bornée à ~5 Gio sous `ardoised` ; un nom d'à côté d'un client mort garde sa place jusqu'au listage suivant de son dossier ; ext4 : création inconnue |
| **chiffrement au repos** (0.19.0, [note](docs/design/2026-12-22-chiffrement-au-repos.md)) : format (bit incompatible 0, étendues de 72 octets, données en ligne scellées, table des clés en objet 4), moteur (scellement avant toute écriture, `Locked` avant toute lecture au-delà du nœud, `NoEntropy` sans effet), activation par reformatage qui remet chaque bloc à zéro (aléa tiré d'abord, coupures essayées : quatre états possibles, note §12), phrase et clé de secours, changement de phrase, rotation de la clé maîtresse ; demandes 16 à 21 au seul client des clés (`+cles`) ; essais de la note, coupures (`ardoise-sim`), fuzzing `sealed`, lecteur indépendant, scénario QEMU `chiffre` avec et sans KVM ; **étape 2 (0.21.0)** : `home` chiffré, noms scellés des dossiers chiffrés, rotation des noms, `check` sans clé | forme, tailles, dates et longueur approchée des noms en clair ; `home` et noms des volumes chiffrés d'avant 0.21.0 en clair, sans réactivation sur place ; l'égalité d'un même nom dans un même dossier entre deux images ; les copies de secrets faites par le compilateur, et celles du client et du noyau ; une seule source d'aléa (`rdrand`) ; rotation dont le rechiffrement doit tenir en une génération ; après une rotation, les anciennes cellules d'un SSD et les blocs libérés avant elle (note §5.5) ; le dialogue de Jaspe et l'assemblage dans Silex ; matériel réel |
| **quotas par client** (0.18.0) : quota d'octets et de fichiers par client de la table ; compte à part et place gardée pour chaque client `prive`, compte commun pour `home` et les clients `partage` ; compte durable (table des domaines, même génération), recompté par `check`, énuméré sous coupure de courant par `ardoise-sim` ; reprise d'un volume d'avant, coupée puis reprise ; essais de l'hôte (`ardoise-serve/tests/quota.rs`, dix) et scénario QEMU `prive` | une place gardée pour `home` et entre clients `partage` (QO-8) ; la place gardée n'est pas écrite sur le volume (redite à chaque démarrage) |
| **ext4 en lecture seule** (`ardoise-ext4`) : superbloc, groupes 64 bits et `flex_bg`, inodes, arbres d'étendues, dossiers linéaires et `htree`, liens, fichiers creux, `inline_data`, sommes `metadata_csum` vérifiées, fonctionnalité inconnue refusée ; table **GPT** (`gres-gpt` de Grès, derrière `ardoise_disk::find` ; secteurs de 512 ou 4 096 octets) ; servi par le protocole `SFS1` (`Ext4Volume`) ; sept images de `mke2fs` relues à l'identique, volumes abîmés parcourus sous budget, cibles de fuzzing `ext4` et `gpt` | rejeu du journal (un volume pas démonté proprement est refusé) ; écriture ext4 (aucune, par construction) ; Miri d'`ardoise-ext4` ; un disque réel |
| **`ext4d` sur Basalte, sur le disque que sert Quartz** (pilote NVMe, relais de lecture seule, protocole `quartz_wire::block`) : table GPT, partition ext4 de `mke2fs`, servie en lecture seule à un client isolé ; `ext4d` ne reçoit que son point de réception et le droit d'appeler le relais ; scénarios QEMU `disque`, `disque-sale` (journal à rejouer : refusé pour de bon), `disque-superbloc` et `disque-inodes` (volume hostile), `disque-mort` (pilote tué pendant une lecture), `disque-panique` (`ext4d` mort d'une panique, sa fenêtre tenue par le relais : relancé, il sert) ; image du disque comparée à l'octet après chacun | un disque réel (rien n'a tourné hors de QEMU) ; choisir la partition quand il y en a plusieurs (deux partitions Linux : refus) ; plusieurs volumes à la fois ; rejeu du journal ; reprise si le relais lui-même meurt (`ext4d` rend la fenêtre et finit, son superviseur le relance) |
| **le volume Ardoise sur la partition d'essai, sous QEMU** (`ardoised` construit avec `partition`, `caps = [receive+tag, endpoint:partition, log]`, relais d'écriture `quartz-partd` de Quartz 0.20.0 devant le pilote NVMe construit avec `ecriture`) : décision de `claim` (vierge → formatée, Ardoise → montée, reste → refusé sans écriture, fenêtre reprise avant tout refus) ; écritures et vidages par `ardoise_blocs::WriteDisk` ; persistance à travers un arrêt par l'ACPI, coupure brutale au milieu d'écritures puis remontage entier, refus d'une partition ext4 et d'une partition d'un autre type, octets hors de la partition comparés à chaque démarrage | un disque réel ; le cache d'un vrai disque vidé sur son support (non observable sous QEMU) ; `ardoised` d'une clé de Silex sur cette partition (l'assemblage choisit la construction) |
| **du disque au volume** (`ardoise-disk`, `ardoise-blocs`) : partition choisie dans la table GPT par type et étiquette, refus si deux conviennent ; ext4 par un type sans écriture, sur un adaptateur du protocole de blocs de Quartz qui ne sait que lire (essais contre le vrai format de fil : aucun message d'écriture ni de vidage, quel que soit le volume, sain, abîmé ou hostile ; mutations : 19, 17 détectées, 2 non viables) ; Ardoise en écriture dans sa seule partition déjà formatée, bornée à ses blocs, contre un faux service de blocs | le volume Ardoise sur disque : `ardoised` reste en mémoire, l'écriture n'est pas accordée et son adaptateur n'existe pas ; la partition confiée en entier (0.13.1, hôte seulement : vierge → formatée, volume Ardoise → monté, autre chose → refus sans écriture, contre un faux relais en blocs relatifs ; pas branchée à `ardoised`) ; la table de secours en fin de disque (seul l'en-tête principal est lu) |
| image de référence figée, relue à l'identique par un lecteur Python indépendant (noms scellés compris depuis 0.21.0, vérifiés dans leur forme sans clé) | anti-retour hors ligne (compteur monotone matériel) ; dates et tailles sous clé |

## Essayer en trois commandes

Il faut Rust 1.96 (la chaîne est fixée par `rust-toolchain.toml`).

```sh
cargo run --release -p ardoise -- mkfs docs ardoise.img   # une image du dossier docs
cargo run --release -p ardoise -- ls ardoise.img design   # lister
cargo run --release -p ardoise -- check ardoise.img       # tout relire, tout vérifier
```

```text
ardoise.img : 148 blocs (592 Kio), 13 objets, 42 blocs utilisés
-         55181  conception.md
-          2953  questions-ouvertes.md
volume : 148 blocs, génération 1, 42 blocs utilisés, réserve 18
…
13 objets, 9 fichiers, 3 dossiers, 75972 octets, 42 blocs atteints, 42 blocs lus
sain
```

Puis `ardoise cat ardoise.img design/conception.md` relit un fichier en
vérifiant la somme de chaque étendue. L'image se modifie en place, une
génération validée par commande :

```sh
ardoise mkdir ardoise.img notes                    # dossier créé : génération 2, 9 blocs écrits
ardoise put ardoise.img README.md notes/lisez-moi  # copier un fichier de l'hôte ; un fichier remplacé garde son contenu jusqu'à ce que le nouveau soit entier
ardoise rm ardoise.img notes/lisez-moi             # fichier, ou dossier vide
ardoise detache ardoise.img notes/lisez-moi        # retirer la seule entrée, sans toucher l'objet : pour une entrée que rm refuse comme corrompue (check dira l'objet orphelin)
ardoise libere ardoise.img 17                      # libérer l'objet orphelin de ce numéro (celui que check affiche) et ce qu'il contient
ardoise scrub ardoise.img                          # relire chaque bloc ; réparer une copie de superbloc
```

Un volume chiffré (0.19.0) : `ardoise mkfs docs ardoise.img --chiffre`
lit la phrase sur l'entrée standard et écrit une fois la clé de secours ;
`ardoise cat ardoise.img prive/x/y --phrase` (ou `--secours`) lit le
secret sur l'entrée standard. Ce que `mkfs` range est au domaine du
système, en clair ; seuls les comptes qu'`ardoised` crée (dossiers privés
et, depuis 0.21.0, `home`) sont chiffrés, noms compris.

Abîmez un octet de l'image et
relancez `check` : il dit quel bloc, quel objet, quelle règle. Code de
sortie : 0 sain, 1 arbre corrompu, 2 image illisible, commande fautive ou sortie fermée,
3 arbre sain mais copies de superbloc dégradées (refusée, illisible, ou
miroir qui ne dit pas la même chose que son primaire).

## Dans Silex : le service de fichiers

`services/` est un espace de travail à part : il dépend de Basalte, pris
à la révision de `basalte.rev` dans un clone que `scripts/basalte.sh` pose
sous `target/basalte` (le dépôt source n'est jamais modifié).

```sh
scripts/services.sh fichiers                      # services, image de démarrage, partition
scripts/essai-fichiers.py target/essai/fichiers/esp target/essai/fichiers/travail
scripts/services.sh fichiers ardoised/essai-mort  # le service meurt sur commande
scripts/essai-fichiers.py target/essai/fichiers/esp target/essai/fichiers/travail mort
scripts/services.sh disque                        # pilote NVMe et relais de Quartz, ext4d, son témoin
scripts/essai-fichiers.py target/essai/disque/esp target/essai/disque/travail disque
scripts/essai-fichiers.py target/essai/disque/esp target/essai/disque/travail disque-sale
scripts/essai-fichiers.py target/essai/disque/esp target/essai/disque/travail disque-superbloc
scripts/services.sh disque-mort                   # le pilote NVMe meurt pendant une lecture
scripts/essai-fichiers.py target/essai/disque-mort/esp target/essai/disque-mort/travail disque-mort
scripts/services.sh disque-panique                # ext4d panique une fois, sa fenêtre tenue par le relais
scripts/essai-fichiers.py target/essai/disque-panique/esp target/essai/disque-panique/travail disque-panique
scripts/services.sh disque-hostile                # témoin qui demande tout et admet tout refus typé
scripts/essai-fichiers.py target/essai/disque-hostile/esp target/essai/disque-hostile/travail disque-inodes
scripts/services.sh partition                     # pilote NVMe (écriture) et relais de partition de Quartz, ardoised sur la partition
scripts/essai-fichiers.py target/essai/partition/esp target/essai/partition/travail partition
scripts/essai-fichiers.py target/essai/partition/esp target/essai/partition/travail partition-etrangere
scripts/essai-fichiers.py target/essai/partition/esp target/essai/partition/travail partition-autre-type
scripts/services.sh sous-arbre                    # un enfant qui ne tient qu'une poignée dérivée, bornée à Documents
scripts/essai-fichiers.py target/essai/sous-arbre/esp target/essai/sous-arbre/travail sous-arbre
scripts/services.sh prive                         # dossiers privés : ardoised construit avec une table des clients
scripts/essai-fichiers.py target/essai/prive/esp target/essai/prive/travail prive
```

Le scénario `prive` : `ardoised` construit avec la table
`1:bureau:partage;2:reseau:prive:.reseau` ; le même témoin tient trois
rôles. `reseau` range sa phrase dans son dossier privé, constate qu'il
n'atteint pas `home`, et appelle le bureau ; `intrus`, absent de la table,
est refusé en tout et l'appelle aussi. Le bureau, qui sait par l'étiquette
de chaque appel lequel l'appelle, cherche alors la phrase par `..`, par
des chemins absolus, par son nom, par des renommages et par une poignée
dérivée de tout `home`, n'en trouve rien, reçoit son propre dossier privé
(demande 15), et éteint la machine.

Le scénario `sous-arbre` : le témoin pose `Documents/lettre.txt` et
`secret.txt`, dérive de sa poignée une poignée bornée à `Documents` et
lance `subtree-child`, pris dans l'image de démarrage, avec cette seule
poignée sous `/Documents` (sa propre poignée, venue d'`init` sans
`DUPLICATE`, ne passe pas). L'enfant liste et lit `Documents`, y écrit,
échoue à en sortir par `..`, par un chemin absolu, par un renommage vers
le haut, par des demandes écrites à la main ; il dérive une poignée en
lecture seule, qui n'écrit pas et ne redevient pas inscriptible. Le témoin
constate que rien n'a bougé hors de `Documents`, renonce à la poignée, qui
ne répond plus, et éteint la machine.

Le scénario `partition` démarre quatre fois la même machine sur le même
disque (une image d'octets quelconques à table GPT de `sfdisk`, la
partition d'essai de Silex entre deux voisines) : formatage de la
partition vierge, `persistant.txt` écrit et validé, arrêt par l'ACPI ;
remontage, relecture à l'octet, puis des remplacements de `rafale.bin`
sans fin, interrompus en tuant QEMU ; deux remontages qui relisent un
contenu entier, au moins le dernier tour dit validé. Puis `ardoise check`
et `ardoise cat` sur la partition extraite. Après chaque démarrage, les
octets hors de la partition sont comparés à ceux d'avant.

Les scénarios du disque prennent les services de Quartz (gestionnaire de
périphériques, pilote NVMe, relais) dans un second clone épinglé,
`quartz.rev`, posé par `scripts/quartz.sh` sous `target/quartz` ; le
Basalte d'Ardoise est celui qu'épingle Quartz ou l'un de ses descendants. Le disque est une image de
`scripts/images-ext4.sh` (table GPT, partition ext4 de `mke2fs`, sans
droits d'administrateur), donnée à QEMU comme disque NVMe.

| Programme | Rôle |
|---|---|
| `ardoised` | le service : fabrique le volume (en mémoire, ou sur la partition d'essai avec `partition`), reçoit, fait servir par `ardoise-serve`, répond ; deux `unsafe` (point d'entrée, tampon de messages) |
| `ardoise-witness` | programme d'essai à la place de l'explorateur ; jamais livré |
| `private-witness` | programme d'essai des dossiers privés, aux trois rôles du scénario `prive` ; jamais livré |
| `subtree-witness`, `subtree-child` | programmes d'essai des poignées dérivées : le témoin dérive `Documents` et lance l'enfant, qui ne tient qu'elle ; jamais livrés |
| `partition-witness` | programme d'essai devant `ardoised` sur la partition : écrit, valide, éteint la machine, relit, remplace sans fin ; jamais livré |
| `ardoise-blocs` | le protocole des blocs de Quartz vu comme des secteurs : `ReadDisk` (ne sait que lire, pour `ext4d`), `WriteDisk` (écrit et vide, pour `ardoised` sur la partition) |
| `ardoise-disque` | le point d'appel d'un relais de Quartz et la fenêtre qu'il remplit ou lit ; deux `unsafe` (copies dans la fenêtre) |
| `ext4d` | service ext4 en lecture seule : le disque servi par Quartz (`endpoint:disk`), table GPT, la partition Linux (une seule, sinon refus), même protocole de fichiers ; trois `unsafe` (point d'entrée, tampon de messages, lecture de la fenêtre) |
| `ext4-witness` | programme d'essai devant `ext4d` ; jamais livré |
| `ardoise-blocs` | le disque de Quartz vu comme des secteurs : décrire, confier la fenêtre, lire, rien d'autre ; essayé sur l'hôte |
| `ardoise-boucle` | la boucle d'un service : recevoir une demande, la faire servir, répondre ; avec les poignées dérivées (`serve_derivable`), qui étiquette sur le point de réception que donne `receive+tag` |
| `ardoise-rt` | tampon de messages du fil et `FsLink`, le transport du client sur Basalte : le modèle à recopier par un autre dépôt |

Brancher le service dans un assemblage : `[fs] source = boot:ardoised`,
`caps = [receive+tag, log]` (`+tag` : de quoi fabriquer les poignées dérivées), `quota = 24M`, `restart = 5/30s` ; chez le client,
`after = [fs]` et `caps = [endpoint:fs, …]`, puis
`ardoise_proto::Client::new(FsLink { endpoint, buffer })`
([protocole](docs/design/protocole-fichiers.md)). Pour donner à un enfant
un seul dossier : `client.derive(b"Documents", write)` rend une poignée du
noyau, à mettre sous un préfixe de son espace de noms
(`basalte_sys::spawn::Mount`, droits `SEND | DUPLICATE`) ;
`release` y renonce, pour lui et ses copies.

**Les droits de chaque client** (0.17.0) : l'assemblage construit
`ardoised` avec la variable `ARDOISE_CLIENTS`, une entrée par client,
séparées par `;` : `rang:nom:espace:quota[:fichier,…]`. Le rang est l'indice
du client dans le manifeste **lu par Basalte** (`basalte_manifest::text::
parse`, ordre de lancement), l'étiquette qu'`init` pose sur sa poignée
`endpoint:fs` ; le nom, celui de son dossier privé `prive/<nom>` ;
l'espace, `partage` (`home` en écriture, et son dossier privé par
`client.private(write)`, une poignée à ouvrir comme une poignée dérivée)
ou `prive` (son dossier privé seul, comme racine : un client existant n'a
rien à changer, ses chemins y tombent). Les fichiers nommés sont repris
de `home` dans le dossier privé au démarrage (renommage ; laissés en place
et dit au journal si le dossier privé en a déjà un), validés avant de
servir. Le quota (0.18.0), `<taille>/<nombre>` : octets (suffixes `K`,
`M`, `G`, au plus 1 Tio) et fichiers ou dossiers (au plus un million),
ni l'un ni l'autre nul. Le dossier privé d'un client `prive` est son
compte, sa place gardée (deux fois son quota d'octets, que nul autre ne
prend) ; `home` et les dossiers privés des clients `partage`, un compte
commun borné par la somme de leurs quotas. Au-delà : `QuotaExceeded`,
sans effet. Exemple :
`ARDOISE_CLIENTS="9:bureau:partage+cles:2G/200000;14:reseau:prive:256K/16:.reseau"`.
Le suffixe `+cles` (0.19.0) fait d'un client, un seul, le **client des
clés** : lui seul active le chiffrement, déverrouille, change la phrase,
tourne la clé maîtresse, verrouille (demandes 16 à 21,
[protocole § 2.2.2](docs/design/protocole-fichiers.md)). Il se colle à
l'espace, sans espace ni autre séparateur : `partage+cles` ou
`prive+cles`. Pour un bureau seul client des clés, qui tient `home` :
`<rang du bureau>:bureau:partage+cles:<quota>`, par exemple
`17:bureau:partage+cles:2G/200000`. Deux entrées `+cles` : table refusée
entière ; aucune : personne ne parle de clés (`Denied`).
Un rang absent est refusé ; une table douteuse arrête le service (sortie
définitive). Sans la variable, `home` à tout appelant, comme avant. La
table est à refaire du manifeste à chaque construction : `cargo` reconstruit
`ardoised` quand elle change. Donner `endpoint:fs+give` à un client, c'est
donner son identité, dossier privé compris, à qui il la passe.

Sur la partition d'essai : `ardoised` construit avec `partition`
(`cargo build … -p ardoised --features partition`), `[fs] after =
[partition]`, `caps = [receive+tag, endpoint:partition, log]` (le relais
d'écriture de Quartz, `quartz-partd`, première capacité après le point de
réception), même quota ; le pilote NVMe construit avec `ecriture`, appelé
par ses seuls relais. Manifeste complet : `services/manifests/partition.silex`.
Avec le chiffrement (0.19.0), le quota d'`ardoised` doit couvrir son tas
de 96 Mio (Argon2id) : 104 Mio, et la réserve `[system]` de même
(`services/manifests/chiffre.silex`) ; l'aléa vient de `rdrand` (sous
QEMU : `-cpu max` ou `host`) ; sans lui, le journal dit `no hardware
random, nothing encrypted can be written`. Une phrase ou une clé de
secours ne va jamais au journal. Depuis 0.21.0, `home` est chiffré lui
aussi sur un volume chiffré, noms compris : avant le déverrouillage, le
bureau n'y liste, n'y lit ni n'y crée rien (`Locked`).

**Mémoire d'Argon2id** (mesurée en 0.21.2, essai
`activation_and_unlock_need_argon2id_memory_and_little_more`) : paramètres
d'Onyx au plancher, 64 Mio, trois passes, un fil. Pic du tas, au-delà de
ce que tient déjà le volume : 64 Mio et 64 octets (67 108 928 octets) pour une activation (volume
de 8 Mio), 64 Mio et 32 octets pour un déverrouillage par la phrase,
1 Kio par la clé de secours (sans Argon2id). Le tas de 96 Mio
d'`ardoised` laisse donc 32 Mio au volume, à ses tables et aux 4 Mio
de modifications en attente ; le quota de 104 Mio y ajoute la pile, le code
et les pages de messages. Ne pas descendre sous 104 Mio.

**Activation, étape par étape** (0.21.2) : une ligne de journal à la fin
de chaque étape, écrite quand l'étape est vidée sur la partition, sans
secret ni longueur de phrase : `ardoised: activation step <k>/5 <nom>
done`, que la console série de Silex montre sous le nom du service dans
le manifeste (`fs: activation step 1/5 alea done`, vu dans le scénario
`chiffre`), avec, dans l'ordre, `alea` (aléa tiré, Argon2id compris, rien
écrit : l'ancien volume), `superblocs` (marque d'effacement posée au
bloc 0, puis superblocs effacés : partition que le démarrage suivant
reformate, 0.22.0), `blocs` (chaque bloc à zéro, la marque exceptée : à
reformater), `construit` (volume neuf en clair, vide, marque ôtée),
`active` (volume chiffré validé, clé de secours pas encore
rendue). Pour un scénario de coupure, `ardoised` construit avec
`--features essai-coupure` et `ARDOISE_COUPE_ACTIVATION=<nom>` s'arrête
pour de bon après cette étape (`<service>: stopped after this activation
step (test build), cut now`) : couper la machine à cette ligne laisse
exactement l'état de l'étape. Construction d'essai, marquée
`ARDOISE-TEST-BUILD: ardoised essai-coupure`, jamais livrée :
`scripts/sans-coupure.sh` (dans la porte et dans un travail de la CI, qui
prend les sources de Basalte et de Quartz aux révisions épinglées sans
rien en construire) vérifie que l'`ardoised` de version n'a ni la marque
ni le message d'arrêt.

**Après une coupure à n'importe quelle étape, le démarrage suivant sert
la partition** (0.21.3 ; avant, une coupure après `construit` ou `active`
laissait un volume sans `home` que l'admission refusait pour toujours :
`FAILED private folder refused`). L'admission fait `home` s'il manque ;
sur un volume verrouillé, où il serait en clair, elle admet le client
partagé sans `home` (le client des clés peut déverrouiller ; le reste lui
répond `Denied`), et après chaque déverrouillage l'admission se refait,
**avant** la réponse au déverrouillage (0.21.4) :
`fs: volume unlocked, clients admitted again` ; `home` fait chiffré,
comptes et quotas appliqués. Si elle échoue, le client des clés reçoit
l'échec (`NoEntropy`, code 23, sans aléa), le journal dit
`clients not all admitted again, status <code>`, et le volume reste
ouvert pour les clients vérifiés. Verrouillé, un compte encore à faire se
dit `quota of <nom> applied once unlocked, no access to data until then` ;
tout autre échec, `not applied, FAILED status <code>, its clients get no
access to data`.

**Aucun droit avant le compte, rien en clair sur un volume chiffré**
(0.21.4, relecture de la 0.21.3 ; reproduit sous QEMU par l'assemblage :
volume chiffré laissé sans `home`, démarré sans aléa, `home` et
`prive/*` faits en clair et écrits par Notes). Un client admis n'a aucun
droit sur des données (ni `home`, ni son dossier privé, ni poignée par
`Private`) tant que `Server::account` n'a pas vérifié chacun de ses
dossiers dans son compte ; seul le client des clés garde ses demandes de
clés. Sur un volume chiffré, un dossier de client manquant n'est fait que
si la clé et l'aléa sont là (`can_seal`) : sinon il n'est pas fait, et le
compte dit `Locked` ou `NoEntropy`. Un compte qui échoue après coup
retire le dossier vide qu'il devait ranger, et le client perd ses
poignées dérivées (révoquées) et ses ouvertures. Sur un volume chiffré,
un compte n'est vérifié que si chacun de ses dossiers est **scellé** dans
un domaine chiffré : un `home` resté en clair (volume 0.19 ou 0.20, image
activée sur un arbre déjà là, ou volume que la 0.21.3 a laissé ainsi
après une coupure) est refusé (`Corrupted`), son client n'a aucun droit ;
un tel volume est à reformater (la partition d'essai l'est de toute
façon : `prive` et les autres clients restent servis). Sans table des
clients, `home` à tout appelant n'est donné que sur un volume en clair.
Une réadmission qui ne peut rien valider reverrouille le volume (l'état
des clés le dit) et ne laisse aucun droit ; le déverrouillage suivant
refait tout. Si même le reverrouillage échoue, le journal le dit, l'état
des clés reste `Unlocked` et aucun client n'a de droit. Sans table des
clients, une activation du chiffrement mène là : aucun compte, volume
reverrouillé aussitôt.

**Lisible sans la clé** (vérifié par l'essai
`what_stays_readable_without_the_key`, pas supposé) : la racine,
`system/` (dont `system/version`), `prive` et les noms des clients de la
table ; la table des domaines (pour chaque client : octets et objets
tenus, limites) ; pour chaque objet, même dans un domaine chiffré, sa
taille (celle d'un dossier compris), ses dates de création et de
modification, son parent (donc la forme de l'arbre et le nombre
d'entrées de chaque dossier) et son domaine. Jamais sans la clé : le
contenu des fichiers et les noms des dossiers scellés. Le refus plutôt que la lecture seule :
un dossier hors de son compte n'a ni quota ni place gardée, et sur un
volume chiffré ce qu'il tient serait en clair. Essais `tests/coupure.rs` :
coupure après chacun des vidages de la demande d'activation et de la
réadmission (12 : 11 de l'activation, 1 de la validation de l'admission ;
la 0.21.3 en avait 2 de plus, `home` fait et validé en clair), démarrage avec et sans aléa, verrouillé puis déverrouillé ;
chaque client écrit un motif par chacun de ses chemins, cherché dans
l'image brute, et aucun dossier de client hors d'un domaine chiffré ;
image `mkfs --chiffre` sans aléa ; réponse au déverrouillage. Rouges sur
la 0.21.3 (vidages 9 à 12). Les noms des fichiers écrits sont cherchés
aussi, et les vidages de la seconde réadmission (après le déverrouillage
de chaque image coupée) sont coupés à leur tour. Le volume
reformaté porte `system/version` dès l'étape `construit` (oubli de 0.19.0
à 0.21.2, corrigé). Essais `tests/coupure.rs` d'`ardoise-serve` : chaque
étape coupée, puis `claim`, le serveur et l'admission de la table,
verrouillé puis déverrouillé ; rouges sans la correction.

**Image d'essai chiffrée sur l'hôte** :
`printf '%s\n' "<phrase d'essai>" | ardoise mkfs <dossier vide> <image>
--blocks <N> --chiffre > secours.txt` (aussi `--uuid`, `--time`) : volume
chiffré, phrase lue sur l'entrée standard, clé de secours écrite une fois
sur la sortie, seule sur sa dernière ligne (`tail -n 1 secours.txt` :
16 groupes de 4 chiffres hexadécimaux majuscules séparés par `-`, la forme
que lit `--secours`). Vérifié en 0.21.2 sur une image de 4 096 blocs :
`check` sain, la phrase et la clé de secours l'ouvrent, une autre phrase
non. La clé change à chaque image (aléa de l'hôte) : la garder avec
l'image, jamais dans un dépôt. Le dossier donné
doit être vide : ce que `mkfs` y range est construit avant l'activation,
donc en clair ; `ardoised` crée ensuite `home` et les dossiers privés
chiffrés, et applique les quotas, au premier déverrouillage (0.21.3 :
avant, une telle image était servie sans quotas). Pour la partition d'essai d'un disque, l'image va dans la
partition `silex-essai` (sa taille en blocs de 4 Kio : `--blocks`).
`ardoise cat <image> <chemin> --phrase` (ou `--secours`) relit avec le secret
sur l'entrée standard.

## Chiffres mesurés

`ardoise-mesure`, profil release, volume de 64 Mio en mémoire, sur une
machine partagée (deux cœurs, `nice`) : ordres de grandeur, pas un banc.

| Mesure | Résultat |
|---|---|
| CRC32C logiciel | ≈ 730 Mio/s |
| `mkfs` (64 Mio, 2 000 petits fichiers) | 0,21 s, ≈ 310 Mio/s |
| mémoire de `mkfs` (un fichier de 256 Mio) | 13,7 Mio au plus fort (259 Mio en 0.3.0) |
| lecture séquentielle, chaque étendue vérifiée | ≈ 440 Mio/s |
| `check` complet en flux (18 430 blocs) | 0,13 s, ≈ 570 Mio/s |
| recherche dans un dossier de 2 000 entrées | 106 µs, sans cache — le point faible, traité par le cache de dossiers |
| `sync` d'un fichier neuf de 1 Mio | 1,3 ms, 267 blocs écrits dont 256 de données (11 de métadonnées : nœud, dossier, table des objets, domaines, carte d'espace, superbloc et miroir) |
| blocs écrits par opération validée (volume de 81 Mio, dossier de 2 000 entrées) | créer un fichier vide : 11 à 12 ; renommer : 11 ; supprimer : 10 ; ajouter 4 Kio : 10 ; récrire un octet d'un fichier de 1 Mio : 25 (l'étendue de 64 Kio entière) ; d'un fichier de 64 Mio : 34 (plus tout son arbre d'étendues — la limite dite plus haut) |
| taille du code hors tests (format et cœur) | 7 400 lignes (5 900 sans commentaires ni lignes vides), dont 2 570 pour l'écriture : la cible de 5 500 est dépassée, et c'est dit |
| fichier de 4 Gio par l'outil `ardoise` (0.20.0, fichier image sur l'hôte, machine partagée) | `put` 39 s (130 validations), `check` 7 s (sain), `cat` 31 s, relu à l'octet ; en 0.19.0, refusé à quelques dizaines de Mio (« trop de modifications en attente ») |
| coupures au milieu d'une grosse écriture (0.20.0 ; 384 Kio sous un nom d'à côté, puis installation, vrai client et vrai service) | toutes les coupures, chacune jusqu'à 32 états : le nom final est l'ancien contenu entier ou le nouveau entier |
| coupures de courant explorées (suite de 15 validations, 128 blocs) | 160 coupures, 8 597 états de disque, tous montés, vérifiés et comparés au modèle |
| coupures sur un volume de trois feuilles de carte aux blocs croisés (256 Mio, 2 validations dont celle qui vide une feuille en réécrivant la carte) | 24 coupures, 2 657 états, énumération complète dans le modèle (aucune coupure échantillonnée) |
| mutations de l'écriture (`write.rs`, 0.12.1) | 300 mutants : 221 détectés d'emblée, 36 non viables, 1 arrêté au délai (boucle sans fin), 42 manqués — 37 tués par un essai de borne ajouté, 3 disparus avec l'expression récrite qui les portait (quota, mémoire en attente, rang du voisin d'une feuille), 2 équivalents écartés nommément et justifiés ; les 119 mutants des fonctions concernées rejoués : 113 détectés, 5 non viables, 1 équivalent |
| écrire sur un volume en miettes (S1 ; 256 Mio en mémoire, rempli de fichiers d'un bloc dont un sur deux est supprimé) | 1 Mio validé en 3,9 ms contre 1,4 ms sur le volume neuf (270 blocs écrits contre 265, 78 relus contre 13) ; 8 Mio en 66 ms contre 9,5 ms (2 075 blocs contre 2 060, 82 relus contre 16) ; aucun refus. Sept fois plus lent pour 8 Mio : mesuré par `ardoise-s1`, pas corrigé |
| mutations de la validation (`commit.rs`, `scrub.rs`, `tree.rs`) | 182 mutants : 139 détectés d'emblée (dont 9 par boucle sans fin), 24 non viables, 3 retirés avec le code mort qu'ils visaient, 10 tués ensuite par un test (dont les 5 de la branche qui rend aussitôt un bloc de carte, atteinte en 0.4.1), 6 restants, équivalents ou de pur placement |
| tests | 366 (0.17.0) ; ceux du disque simulé (`ardoise-sim`) ne passent pas sous Miri (aucune ligne `unsafe` ni arithmétique de pointeur à y vérifier), les autres si, sauf les plus lourds, ignorés sous Miri et qui le disent |

## Place dans Silex

Silex est découpé en projets à noms de pierres, chacun dans son dépôt :
Silex (l'assemblage), Basalte (le noyau), Galet (le chargeur), Jaspe (la
boîte à outils graphique), Pyrite (le compilateur et la bibliothèque
standard), Géode (les applications) et **Ardoise** (les fichiers).

Ardoise tient le format, le cœur, l'outil hôte, le protocole de fichiers,
le service `ardoised` et les lecteurs des formats des autres (ext4, GPT). Elle ne décide pas **qui** reçoit quel dossier
(c'est `permd`, dans Silex) : elle fournit le mécanisme (poignées de
dossier, domaines de quota).

Priorités, dans l'ordre : **sécurité, performance, légèreté, qualité,
stabilité, beauté**. Bibliothèques `no_std` + `alloc`, sans `unsafe`,
sans aucune dépendance tierce : les briques communes viennent de Grès
(`gres-gpt` ; `gres-essai` et `gres-crc32` pour les essais et le fuzzing),
à une version publiée, épinglée par son SHA complet ; chaque dépendance git
(Onyx, Grès, Basalte, Quartz) est déclarée dans `dependances.toml` et vérifiée
par `gres-dependances verifier` (porte et CI ; hors de l'outil : les crates du
registre, tenues par les verrous, les dépendances des dépendances, comme
Galet par le `galet.rev` de Basalte, les chaînes Rust et les actions de la CI) (hors la crate vide `rustc-std-workspace-core`
du projet Rust, sous la seule fonctionnalité `rustc-dep-of-std`
d'`ardoise-proto`, que la construction de `std` remplace) ; TDD (avec un écart, dit dans le plan A.2,
pour le cœur de l'écriture en 0.3.3), tests de mutation, fuzzing.

## Construire et vérifier

```sh
./check.sh            # dépendances git (scripts/dependances.sh), fmt, clippy, tests, doc, no_std, aucun C, lecteur indépendant, fuzzing court,
                      # ardoise-proto comme dépendance de std (scripts/std-dep.sh), Miri
                      # par les tranches de la CI (MIRI_SLICES, vérifiées contre ci.yml),
                      # chaque tranche en 720 s au plus et chaque test en 180 s (60 % des
                      # délais de la CI : la porte échoue avant elle)
./check.sh --no-miri  # sans Miri
MIRI_SLICE=1/2 ./check.sh --miri-only ardoise-core   # une tranche seule, comme un travail de la CI
scripts/mutations.sh ardoise-format                        # campagne de mutations
scripts/mutations.sh ardoise-ext4                          # de même : ardoise-disk
scripts/mutations-ecriture.sh validation commit.rs scrub.rs tree.rs   # mutations de l'écriture, jugées aussi par ardoise-sim
cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- image --seconds 60  # fuzzing d'images hostiles
cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- write --seconds 60  # écriture contre le modèle de référence
cargo test --release -p ardoise-sim --test coupures -- --nocapture            # campagne de coupures de courant
cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- sealed --seconds 60 # images chiffrées hostiles
cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- blocs --seconds 60  # dates, espace, copie, noms d'à côté
scripts/services.sh chiffre && python3 scripts/essai-fichiers.py target/essai/chiffre/esp target/essai/chiffre-run chiffre  # QEMU
cargo run --release -p ardoise-fuzz --bin ardoise-mesure   # débits
scripts/images-ext4.sh [--refaire]                         # images ext4 d'essai (mke2fs, sans droits), sous target/ext4-images (lien, verrou gardé ; l'ancienne fabrication effacée au lancement suivant)
cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- ext4 --seconds 60   # volumes ext4 abîmés
python3 outils/lire.py tests/vecteurs/reference.img        # lecteur indépendant
```

## Feuille de route

| Jalon | Version | Où | Contenu |
|---|---|---|---|
| — | 0.1.0 | — | projet et conception (fait) |
| A.1 | 0.2.0 | hôte | format v1, lecture vérifiée, outil `mkfs`/`ls`/`cat`/`check`, fuzzing d'images hostiles (fait) |
| relecture n° 1 | 0.2.1 à 0.3.1 | hôte | les 21 constats de la relecture adversariale, format v2 (fait) |
| A.2 | 0.3.2 à 0.4.0 | hôte | écriture COW, lots atomiques, quotas, preuve des coupures, `scrub` (fait) |
| A.3 | 0.6.0 pour le protocole | hôte | protocole de fichiers (fait, en avance, à la demande du premier bureau) ; cache partagé, lectures parallèles (à faire) |
| — | 0.5.0 | hôte | relecture n° 2 : le banc juge les refus (fait) |
| — | 0.7.0 | Silex (QEMU) | `ardoised` sur un volume en mémoire, lecture et écriture, relance (fait, en avance) |
| — | 0.8.0 | hôte | ext4 en lecture seule et GPT, servis par le même protocole (fait, à la demande de l'explorateur) |
| — | 0.9.0 | Silex (QEMU) | `ext4d`, ext4 en lecture seule sur un disque embarqué (fait ; remplacé en 0.13.0 par le disque que sert Quartz) |
| — | 0.11.0 | hôte | du disque au volume (`ardoise-disk`), contre un faux service de blocs (fait) |
| A.4 | 0.13.0 | Silex (QEMU) | `ext4d` en lecture sur le disque servi par Quartz (fait sous QEMU ; pas sur un disque réel) |
| — | 0.13.1 | hôte | la partition confiée : formater le vierge, monter Ardoise, refuser le reste (fait, contre un faux relais ; pas branché) |
| — | 0.14.0 | hôte | Grès : la table GPT par `gres-gpt` (`ardoise-gpt` retirée), générateur et somme des essais de Grès (fait) |
| — | 0.14.1 | hôte | intégration continue : mesure de mémoire robuste, Miri en tranches (fait) |
| — | 0.15.0 | Silex (QEMU) | le volume Ardoise sur la partition `silex-essai`, par le relais d'écriture de Quartz : persistance, coupure, refus (fait sous QEMU ; pas sur un disque réel) |
| — | 0.16.0 | Silex (QEMU) | poignées dérivées : bornées à un dossier, jamais élargies, transmissibles, révocables (fait ; demande A4 de Pyrite) |
| — | 0.16.1 | Silex (QEMU) | poignées dérivées sans relais, par `receive+tag` de Basalte 0.14.0 (fait) |
| — | 0.17.0 | Silex (QEMU) | un dossier privé par service, table des clients, demande 15 (fait ; chiffrement au repos en 0.19.0) |
| — | 0.18.0 | Silex (QEMU) | un quota d'octets et de fichiers par client, place gardée des dossiers privés, comptes durables (fait ; Basalte 0.28.0 épinglé) |
| — | 0.19.0 | Silex (QEMU) | chiffrement au repos des dossiers privés, étape 1 : phrase, clé de secours, rotation, partition reformatée (fait ; Onyx 0.17.0 épinglé ; étape 2 en 0.21.0) |
| — | 0.20.0 | Silex (QEMU) | gros fichiers par blocs et installation atomique, copie côté service, dates de création et de modification, espace et quota (fait) |
| — | 0.21.0 | Silex (QEMU) | chiffrement, étape 2 : `home` et noms des dossiers chiffrés ; suppression d'un arbre, version d'un dossier (fait) |
| A.5 | à venir | Silex | service `fs` en écriture |
| A.6 | à venir | hôte puis Silex | instantanés |

## Documentation

- [Conception](docs/design/conception.md) — frontière, menace, état de
  l'art, **format v2 à l'octet**, décisions. Son § 6.3 : du disque au
  volume, ce qui s'écrit et ce qui ne s'écrit jamais.
- [Protocole de fichiers](docs/design/protocole-fichiers.md) — ce que se
  disent le service et ses clients, mot par mot. Son § 5.1 : ce qu'un
  éditeur de texte y trouve pour enregistrer.
- [Questions ouvertes](docs/design/questions-ouvertes.md).
- [Plans des jalons](docs/plans/00-regles-communes.md).
- [Journal des versions](CHANGELOG.md).

## Licence

MIT OR Apache-2.0 (voir `LICENSE-MIT`, `LICENSE-APACHE` et `NOTICE`).
