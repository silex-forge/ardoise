# Ardoise — questions ouvertes

Chaque question : ce qu'il faut trancher, la recommandation (selon l'ordre
sécurité > performance > légèreté > qualité > stabilité > beauté), le coût
d'une erreur. Les questions Q-A1 à Q-A4, Q3, Q4 et Q10 de l'étape 3 sont
**tranchées** dans la [conception](conception.md), section 8.

## QO-1 — Somme cryptographique

Faut-il, après la v1, un algorithme 2 (par exemple BLAKE3 tronqué à
64 bits ou SHA-256 tronqué) pour qu'une modification hors ligne qui ne
connaît pas une clé soit détectée ? **Recommandation :** non tant
qu'Ardoise n'a pas de clé (une somme sans clé n'authentifie rien, même
cryptographique) ; à reprendre avec le chiffrement par domaine. **Coût
d'une erreur :** aucun en format (champ d'algorithme et somme de
64 bits déjà prévus).

## QO-2 — `fsync` d'un seul fichier

Un journal court par fichier (« log tree » de btrfs) éviterait qu'un
`sync` attende toute la génération. **Recommandation :** non avant une
mesure qui le justifie (une base de données sur Silex). **Coût :** un
`sync` peut attendre les données d'autres clients (≤ 8 Mio sales par
lot).

## QO-3 — Repli de montage sur une génération plus ancienne

Si la racine de la génération la plus haute est illisible (somme fausse
alors que le superbloc est valide), faut-il essayer la génération
précédente, comme le retour arrière d'« uberblock » de ZFS ?
**Recommandation :** non en v1 : avec l'ordre de validation, ce cas
suppose un disque qui ment ; et les blocs de la génération précédente
peuvent déjà avoir été réemployés (ils redeviennent libres dès que la
suivante est durable), le repli rendrait alors des `Corrupted` en cascade
plutôt qu'un état ancien. Le montage le signale, `check` le dit.
**Coût :** un volume dont la racine est abîmée n'est lisible qu'après
une réparation hors ligne (outil futur).

## QO-4 — Cache de blocs du service

8 Mio, 16 éclats, LRU par éclat (plan du jalon 3.3 de Silex).
**Recommandation :** le construire dans `ardoise-core` derrière le trait
`BlockDevice` (jalon A.3), pour le prouver sur l'hôte par des fils réels
et l'explorateur d'entrelacements de Basalte quand il existera en crate.
**Coût :** aucun pour le format.

## QO-5 — Accélération de CRC32C

L'instruction `crc32` de SSE 4.2 calcule CRC32C à plusieurs Go/s ; la
table logicielle (8 tables, 8 octets par pas) en fait un peu plus de
1 Go/s. **Recommandation :** l'accélération vient avec le noyau, qui dira
si le processeur l'offre ; la bibliothèque garde la version logicielle
comme référence et pour Miri. **Coût :** débit de vérification des
données divisé par deux à quatre en attendant.

## QO-6 — Taille minimale du volume

64 blocs (256 Kio) suffisent aux tests et aux vecteurs. Un volume réel a
une réserve d'au moins 16 Mio. **Recommandation :** garder 64 pour les
tests ; l'outil avertit sous 64 Mio. **Coût :** aucun.

## QO-7 — Dossiers privés : chiffrement au repos et origine de la table

Depuis 0.17.0, chaque service a son dossier privé (`prive/<nom>`), que nul
autre client n'atteint par le protocole. Deux limites restent.
**Au repos** — *traité en 0.19.0 (étape 1)* : une fois le chiffrement
activé par le client des clés (le bureau), les fichiers des dossiers
privés des clients `prive` sont chiffrés et authentifiés (XChaCha20-
Poly1305, Onyx), sous une clé maîtresse que seule la phrase (Argon2id) ou
la clé de secours ouvre. *Étape 2 en 0.21.0* : `home` (avec les dossiers
privés des clients `partage`) est chiffré lui aussi, et les noms des
dossiers chiffrés le sont ; un voleur du disque n'y lit que la forme
(arborescence, nombre d'entrées, tailles, dates, longueur des noms à 32
octets près). Restent ouverts : `ardoised` les lit en clair une fois
déverrouillé (il les sert) ; un volume chiffré d'avant 0.21.0 garde
`home` et les noms existants en clair (pas de réactivation sur place :
rendre la partition vierge hors de Silex, puis activer, note §13.4) ;
aucune clé par service (Obsidienne) ;
une seule source d'aléa, l'instruction du processeur (pas de service
d'entropie du noyau). Note : `2026-12-22-chiffrement-au-repos.md`. **La table** vient de
l'assemblage à la construction (`ARDOISE_CLIENTS`) : elle doit être
refaite du manifeste à chaque fois. La lire au démarrage dans le manifeste
de l'image demanderait à `ardoised` la capacité `boot-image` (l'image
entière, micrologiciels et réseau enregistré compris) et un lecteur du
format binaire du manifeste de la même version que l'`init` qui tourne :
écarté pour 0.17.0. **Recommandation :** que Basalte donne un jour au
service, dans son bloc de départ, le nom de chaque client de son point de
réception ; la table n'aurait plus que les espaces. **Coût :** aucun pour
le format.

## QO-8 — Quotas : une place gardée seulement pour les clients `prive`

Depuis 0.18.0, chaque client de la table a un quota d'octets et de
fichiers (protocole, 2.2.1). Les clients `prive` ont chacun leur compte,
leur place gardée ; les clients `partage` ont un compte commun, `home`
et leurs dossiers privés, sans place gardée. Deux limites restent. **Le
compte commun** : deux clients `partage` se partagent la somme de leurs
quotas ; l'un peut prendre la part de l'autre (un fichier de `home` n'a
qu'un compte, celui du dossier où il est). **Recommandation :** un seul
client `partage` par volume (le bureau, aujourd'hui), ou un dossier
partagé par client. **La place gardée** n'est pas écrite sur le volume :
elle vaut tant qu'`ardoised` tourne, redite à chaque démarrage depuis la
table ; un volume que le bureau a rempli avant 0.18.0 ne la rend qu'à
mesure que le bureau libère (ce qui grandit ailleurs reste refusé
d'ici là). **Coût :** aucun pour le format.
