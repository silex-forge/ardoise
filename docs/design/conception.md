# Ardoise — conception

Ardoise est le système de fichiers de Silex. L'ardoise est la pierre sur
laquelle on écrit, et elle se délite en feuillets : les instantanés que
son format prépare. Ce document est la référence de conception ; il fait
foi pour le format v2 (section 5), que le code de `ardoise-format`
applique à l'octet.

Ordre des priorités, pour chaque arbitrage : **sécurité, performance,
légèreté, qualité, stabilité, beauté**.

Origine : la conception de l'étape 3 de Silex (fichiers et terminal,
2026-12-07, §8 « silexfs ») décrivait un système de fichiers à copie sur
écriture ; Ardoise la reprend, la passe au crible des systèmes existants
(section 3) et s'en écarte là où la section 4 le dit.

## 1. Frontière

| Dans Ardoise | Hors d'Ardoise (où) |
|---|---|
| format sur disque (`ardoise-format`, sans entrée-sortie, `no_std` + `alloc`) | table GPT, service de blocs `blocksvc` : Silex |
| copie sur écriture, validation des lots, allocateur, carte d'espace (`ardoise-core`) | autorisations, identités, invites, mémoire des décisions : `permd` (Silex) |
| sommes de contrôle, vérification à chaque lecture, `check`, `scrub` | **qui** reçoit quel dossier, création des bacs à sable : `permd` ; Ardoise fournit le mécanisme (domaines) |
| domaines de quota (mécanisme : compte, limite, genre) | chargement des programmes, espace de noms par processus (`rt::fs::resolve`) : Silex |
| service de fichiers `fs` et son protocole `silex-proto-fs` (le serveur possède son protocole) | interpréteur de commandes, `ls`, `cp`… du système : Silex |
| outil hôte `ardoise` (créer, lister, lire, vérifier une image) | intégration dans l'image de Silex, second disque QEMU : `xtask` de Silex |
| disque simulé à injection de coupure, modèle de référence, fuzzing des images hostiles | — |

Crates : `ardoise-format` (structures, encodage, sommes), `ardoise-core`
(montage, lecture vérifiée, construction d'image ; écriture à partir du
jalon A.2 ; sans entrée-sortie, derrière le trait `BlockDevice`),
`ardoise` (outil hôte, `std`), `ardoise-fuzz` (propriétés, fuzzing,
mesures ; développement seulement), `ardoise-sim` (disque simulé qui
tient le journal des écritures et des vidages et énumère les états
possibles après une coupure ; développement seulement), puis `silex-proto-fs` et `fs` (service, sur `silex-rt`). Seules
les deux dernières dépendront de Silex.

## 2. Modèle de menace

### 2.1 Attaquants

| N° | Attaquant | Ce qu'il tient | Ce qu'il veut |
|---|---|---|---|
| M1 | **Image fabriquée** (disque échangé, image téléchargée, outil hôte compromis) | tout le contenu du volume, **sommes comprises** | panique, boucle sans fin ou mémoire sans borne dans `fs` ou dans l'outil ; lecture hors du volume ; données d'un objet rendues pour un autre ; contournement des droits par un format trompeur |
| M2 | Pilote de bloc compromis | les réponses du disque | idem M1, plus mentir sur la durabilité |
| M3 | Application hostile | ses poignées de dossier, ses requêtes | sortir de son dossier (`..`, préfixes), épuiser le disque ou le service, lire la rémanence d'un ancien contenu |
| M4 | **Coupure de courant** (pas un attaquant : l'accident le plus courant) | l'instant de la coupure, les écritures en vol, l'ordre réel des écritures du disque | un volume entre deux états, des données à moitié écrites |

Hors champ : chiffrement et authentification du disque (un attaquant hors
ligne peut lire et modifier un volume ; Ardoise garantit seulement qu'il
ne fait ni paniquer ni boucler le système, et que toute modification qui
ne recalcule pas les sommes est détectée) ; attaquant physique sur la
mémoire.

### 2.2 Défenses

| Attaque | Défense |
|---|---|
| Somme recalculée par M1 | **une somme juste n'authentifie rien** : chaque lecteur vérifie aussi bornes, genre, niveau, objet, générations, ordre des clés ; tout invariant de la section 5 est vérifié avant usage |
| Cycle de pointeurs (un bloc qui désigne un ancêtre) | le niveau d'un pointeur **décroît strictement** à chaque descente (radix et arbres B+) : la profondeur est bornée par construction, aucun cycle ne peut se parcourir |
| Profondeur absurde | radix ≤ 7 niveaux, arbres B+ ≤ 8 niveaux, vérifiés sur le pointeur racine |
| Bloc partagé, DAG, pointeurs croisés | chaque bloc de métadonnées porte sa position ou son objet dans son en-tête (une position, un bloc) ; `check` marque chaque bloc avant de le lire et refuse le second renvoi (`SharedBlock`) sans le relire |
| Longueurs annoncées géantes | aucune allocation proportionnelle à une valeur lue sans borne préalable ; tailles plafonnées (fichier 2³² blocs, dossier 65 536 entrées, nom 255 octets) |
| Travail sans borne | chaque opération porte un **budget de blocs lus** ; épuisé → `WorkLimit` ; prouvé par un périphérique qui compte |
| Étendue hors volume, sur un superbloc, qui en chevauche une autre | refusée (`Corrupted`) avant toute lecture |
| Dossier qui se contient (cycle d'objets) | la résolution de chemin est bornée par le chemin donné ; `check` tient l'ensemble des objets vus et refuse un objet atteint deux fois ou dont le parent ne correspond pas |
| Écriture déchirée, mal dirigée, fantôme | somme rangée dans le **pointeur parent** (et non dans le bloc), génération de naissance dans le pointeur **et** dans l'en-tête du bloc |
| Coupure de courant | copie sur écriture, ordre écrire → vider → superbloc → vider (section 6) ; preuve par exploration des coupures (jalon A.2) |
| Disque qui ment sur la durabilité | `NotDurable` ou premier échec d'écriture ou de vidage → **lecture seule** (Q10) |
| Traversée par `..` | le serveur n'a pas de chemin : un nom refuse `.`, `..`, `/`, NUL ; la résolution du cœur ne connaît pas `..` |
| Poignée donnée à un enfant, puis élargie (M3) | une poignée dérivée (0.16.0, protocole 2.1) est un `SEND` étiqueté par le service ; l'étiquette, que le client ne change pas, désigne un dossier pris dans le sous-arbre de qui dérive, en écriture seulement si celui-ci écrit ; une étiquette dérivée inconnue est refusée, jamais confondue avec un appelant d'`init` (bit 63) ; renoncer révoque par le noyau la poignée, ses copies et ses descendantes ; 64 vivantes au plus, 16 par origine. Le service étiquette sur son propre point de réception (`receive+tag`, Basalte 0.14.0) sans jamais tenir `MANAGE` : il ne peut révoquer que dans l'espace du serveur (bit 63), jamais un client d'`init` ; il n'apprend pas la mort de l'enfant d'un client (aucun signal du noyau) : le lanceur renonce pour lui, à la fin de l'enfant |
| Un service lit les fichiers d'un autre (secrets d'un service dans un dossier partagé) | dossier privé par service (0.17.0, protocole 2.2) : la table des clients, donnée par l'assemblage, associe à chaque étiquette d'`init` (son rang, qu'il ne change pas) un nom ; `prive/<nom>` n'est atteint que par lui (racine pour `prive`, poignée de la demande 15 pour `partage`), jamais par une poignée dérivée, jamais par deux rangs ; rang absent refusé ; aucun chemin ne remonte et le service ne descend que dans un dossier, un lien n'est jamais traversé même d'un volume qui le résoudrait. En clair au repos (chiffrement à venir, QO-7) |
| Rémanence | un bloc n'est publié qu'entièrement écrit ; un trou se lit en zéros sans bloc |
| Objet réemployé | identifiant 48 bits **jamais réemployé** (compteur dans le superbloc) |
| Volume d'un format plus récent | version et bits incompatibles vérifiés sur chaque copie du superbloc : refus du volume entier, jamais de repli sur une génération plus ancienne |
| Épuisement du disque | domaines de quota par application, réserve de 2 % pour le système et les validations, plancher des libérations fermé à tous (5.11) |

## 3. Idées reprises de l'existant

Colonnes : **verdict** (adoptée, adaptée, écartée), **raison** (par
priorité), **coût**, **piège connu**. Sources en section 9 ; « non
sourcé » marque ce qui n'a pas été relu pour ce document.

| Idée | Chez | Verdict | Raison | Coût | Piège connu à éviter |
|---|---|---|---|---|---|
| Copie sur écriture de tout l'arbre, racine changée par le superbloc | ZFS, btrfs, APFS, bcachefs | **adoptée** | sécurité des données : état toujours cohérent, pas de `fsck` ni de journal à rejouer ; qualité : un seul chemin d'écriture | écritures amplifiées (chemin jusqu'à la racine), amorties par lots | fragmentation des fichiers réécrits au milieu : allocation retardée, étendues plafonnées |
| Journal des métadonnées | ext4 (JBD2), XFS | **écartée** | la copie sur écriture donne l'atomicité ; journal + COW = deux mécanismes à prouver | — | — |
| Journal court pour `fsync` (« log tree ») | btrfs | **écartée en v1 et v2, piste notée** | légèreté ; `sync` global suffit tant qu'aucune base de données ne mesure de `sync` trop lents | un `sync` valide toute la génération | une charge à `fsync` fréquents réécrit les chemins de l'arbre à chaque fois |
| Superblocs multiples | ext4, btrfs, F2FS, ZFS (étiquettes) | **adaptée** | stabilité : deux superblocs alternés en tête **et** leurs miroirs aux deux derniers blocs, écrits dans le même lot | un bloc de plus par validation | un miroir jamais relu ne sert à rien : le montage lit les quatre, `check` et `scrub` comparent |
| Somme dans le **pointeur parent** (arbre auto-validant) | ZFS, btrfs | **adoptée** | sécurité : détecte écritures fantômes, mal dirigées, déchirées | — | une somme dans le bloc lui-même ne détecte pas un bloc valide écrit au mauvais endroit |
| **Sommes des données** | ZFS, btrfs, bcachefs | **adoptée** (Q-A1) | sécurité : une corruption silencieuse rend `Corrupted` au lieu de données fausses | 8 octets par étendue ; lecture d'une étendue entière pour en vérifier une partie, d'où **étendues ≤ 16 blocs (64 Kio)** | sans redondance, une somme fausse ne se répare pas : c'est le but |
| Algorithme de somme nommé dans le superbloc | btrfs (`csum_type`), ZFS | **adoptée, promesse réduite** | stabilité : changer d'algorithme de détection ; **pas** de passer à une somme cryptographique sans nouveau format (5.14) | 1 octet ; champ de somme de 64 bits dont 32 servent | une empreinte tronquée à 64 bits n'est pas cryptographique |
| Bits de fonctionnalité incompatibles, compatibles en lecture seule, compatibles | ext4 | **adoptée** (v2) | stabilité : un lecteur ancien refuse, lit sans écrire ou ignore, selon ce qu'il ne connaît pas | 12 octets du superbloc | réutiliser un champ existant pour une signification nouvelle : toujours un bit |
| Génération de naissance dans chaque pointeur | ZFS (« birth txg ») | **adoptée** | rend possibles sans changer le format : instantanés, envoi incrémental, `scrub` incrémental ; renforce la détection des écritures perdues | pointeur de 32 octets au lieu de 16 | — |
| Étendues au lieu de blocs indirects | ext4, XFS, btrfs, APFS | **adoptée** | performance, légèreté | — | — |
| Allocation retardée | ext4, XFS | **adoptée** (A.2) | performance : un fichier écrit en plusieurs fois reçoit des blocs contigus | données en mémoire jusqu'au lot | ext4 a perdu des contenus sur « tronquer puis réécrire » sans `fsync` : chez Ardoise, données et métadonnées d'un lot sont validées ensemble, « écrire un temporaire puis renommer » est toujours sûr |
| Données en ligne dans le nœud | ext4 (`inline_data`), btrfs | **adoptée** | légèreté, performance : un petit fichier coûte un bloc | — | — |
| Répertoires indexés | ext4 (htree), XFS, F2FS, btrfs | **adoptée** : arbre B+ COW | performance : une insertion coûte O(log n) blocs au lieu de réécrire la suite triée | un arbre B+ à écrire et prouver (le même code de descente sert aux étendues) | ordre de clés trompeur dans une image fabriquée : vérifié à chaque nœud |
| Arbres B+ COW génériques | btrfs, bcachefs | **adaptée** | qualité : un arbre B+ pour les dossiers et les longues listes d'étendues ; la table des objets reste un **radix** (identifiants croissants jamais réemployés : dense, sans rééquilibrage) | — | **ENOSPC des arbres** : une suppression COW a besoin de blocs neufs → réserve |
| Réserve d'espace | btrfs (réserve globale), ext4 (blocs réservés) | **adoptée** (Q-A2) | stabilité : une suppression validée seule passe **toujours**, même quand le domaine système a rempli le volume (plancher des libérations, 5.11) | 2 % du volume (bornes en 5.11) | sans réserve, un volume plein ne peut plus rien supprimer |
| Instantanés | ZFS, btrfs, APFS, bcachefs | **adaptée : prête dans le format, livrée après l'étape 3** (Q-A4) | la naissance dans chaque pointeur les rend peu coûteux ; YAGNI tant qu'aucun client ne les demande | rien en v2 (objet 3 réservé) | compter l'espace partagé : un bloc est compté au domaine qui l'a fait naître |
| Clones inscriptibles, `reflink` | ZFS, btrfs, XFS, APFS | **écartée en v2** | légèreté : exige des comptes de références par bloc ; Géode déduplique par empreinte | — | comptes de références désynchronisés après coupure |
| Sous-volumes | btrfs, ZFS | **écartée** | les domaines de quota donnent la frontière de compte | — | — |
| Quotas par projet | XFS, ext4, btrfs (qgroups) | **adoptée sous forme de domaines** | sécurité : quotas par application ; compte exact au bloc, à la naissance | table des domaines (objet 1) | qgroups de btrfs, recompte global coûteux : ici jamais de recompte ; `rename` d'un dossier entre domaines refusé, d'un fichier recompté en O(1) par son compte de blocs |
| Compression transparente | ZFS, btrfs, bcachefs, APFS | **écartée en v2** (drapeau réservé dans l'étendue) | sécurité : un décompresseur est un analyseur d'entrée hostile de plus ; légèreté | — | — |
| Chiffrement | APFS, ext4/F2FS (fscrypt), ZFS, bcachefs | **écartée en v2, réservations faites** (5.13) : bit incompatible, drapeau et nonce par objet, étendue chiffrée de 72 octets (nonce aléatoire rangé, étiquette), noms chiffrés (longueur sur 16 bits, place de 312 octets), identité (utilisateur, application) par domaine | sécurité future : un chiffrement **authentifié par utilisateur × application** prolonge les bacs à sable ; exige une primitive auditée | rien tant que le bit est nul | chiffrer les données sans authentifier les métadonnées (non sourcé) ; forme de l'arborescence et tailles visibles |
| Déduplication en ligne | ZFS (DDT) | **écartée** | légèreté (1 à 5 Go de RAM par To) | — | effondrement sans mémoire |
| Envoi incrémental | ZFS, btrfs | **rendue possible, non livrée** | la naissance suffit | — | — |
| Vérification en ligne (`scrub`) | ZFS, btrfs, bcachefs, XFS | **adoptée** (A.2) | stabilité : trouver une corruption avant un lecteur | lecture de tout le volume, par pas bornés | — |
| Réparation automatique | ZFS, XFS, bcachefs | **adaptée** : superblocs seulement (miroirs) | sans redondance des données il n'y a rien à réparer ; une réparation qui devine détruit des données | — | — |
| Métadonnées en double | btrfs (DUP), ZFS (blocs *ditto*) | **écartée en v2** (Q-A3), champ prévu | sur un seul disque, le double protège des secteurs défaillants, pas d'une image fabriquée | — | — |
| RAID intégré | btrfs, ZFS, bcachefs | **écartée** | un seul disque | — | trou d'écriture du RAID 5/6 de btrfs |
| Groupes d'allocation | XFS, ext4 | **écartée** | l'allocation se fait au lot, par un seul fil de validation | — | — |
| Structure journalisée, nettoyeur | F2FS, LFS | **écartée** | un nettoyeur est une seconde source de complexité | — | — |
| TRIM / `discard` | ext4, btrfs, F2FS | **adaptée** (après A.2) : par lots, après la validation qui libère | performance sur SSD, image creuse | — | un `discard` avant que la génération libératrice soit durable perd des données |
| Barrières (`flush`, FUA) | tous | **adoptée** | sécurité des données | deux vidages par lot | un `flush` qui échoue ne doit **jamais** laisser croire les données écrites (PostgreSQL, LWN 2018 ; Rebello et al., ATC 2020) → lecture seule au premier échec |
| Défragmentation, redimensionnement | ext4, btrfs, XFS | **écartées en v2** ; un volume plus petit que sa partition reste lisible (5.2), agrandir sera simple (carte d'espace en radix) | YAGNI | — | la défragmentation casse le partage des instantanés |
| Attributs étendus, ACL, liens, permissions Unix | ext4, XFS, btrfs | **écartées** | l'autorité, ce sont les capacités ; les liens rouvrent la traversée de chemin | — | — |
| Intégrité authentifiée par fichier (Merkle) | fs-verity, Fuchsia blobfs | **écartée dans Ardoise** : Géode vérifie l'authenticité des paquets | une seule vérification d'authenticité dans le système | — | — |
| Service en espace utilisateur, client qui marche les chemins | Fuchsia, Redox, Plan 9 | **adoptée** | sécurité : une poignée de dossier confine par construction | — | `..` jamais côté serveur |
| Surveillance des changements | inotify | **écartée à l'étape 3** | état par client dans un service sans état | — | — |

## 4. Écarts à la conception de l'étape 3 et au brouillon d'Ardoise

| Écart | Avant | Ardoise v2 | Raison, coût |
|---|---|---|---|
| Signature | `SILEXFS\0` | `ARDOISE\0` | le projet porte son nom |
| Sommes | métadonnées seules | métadonnées **et données** | Q-A1 ; 8 octets par étendue |
| Pointeur | 16 octets | 32 octets (naissance, somme 64 bits, niveau) | instantanés futurs, profondeur vérifiable |
| Superblocs | 2 | 4 (deux alternés, deux miroirs) | stabilité ; un bloc écrit de plus par lot |
| Radix | 5 niveaux de 256 | jusqu'à 7 niveaux de 127, hauteur variable | pointeurs de 32 octets et en-tête ; un petit volume n'a qu'un niveau |
| Blocs de radix et de carte | « en-tête dans chaque bloc de métadonnées » | **avec en-tête** (v2 ; le v1 n'en avait pas) | le v1 jugeait la somme du parent suffisante : elle ne dit pas **où** est le bloc, et un même bloc de radix pouvait être désigné de 127 positions (relecture n° 1, C1 : 4 Gio pour une image de 256 Kio). Coût : une entrée sur 128, 256 bits sur 32 768, un découpage en base 127 |
| Dossiers | suite triée de blocs | arbre B+ COW | performance des insertions |
| Clé des dossiers | brouillon : (FNV-1a 64 du nom, nom) | **le nom seul** (ordre des octets) | le nom complet est de toute façon dans la clé ; le hachage n'apporte rien à un arbre COW et rend la liste désordonnée ; sans hachage, aucune collision fabriquée possible ; coût : comparaisons de noms entiers dans les nœuds internes (≤ 255 octets) |
| Nœud d'objet | — | champ **parent** et **compte de blocs** | parent : refuser un `rename` qui mettrait un dossier dans son propre sous-arbre, et vérifier l'arbre ; compte : recompte O(1) d'un fichier qui change de domaine |
| Domaine | `{limite, usage}` | 128 octets : `{limite, usage, utilisateur, application, genre, chiffrement, version de clé}` | genres (`config`, `cache`, `data`, `user`, `system`) ; un domaine par utilisateur × application, clé dérivée du même couple (5.13) |
| Versions | brouillon : 0.1.0 = format et outil | 0.1.0 = projet et conception ; jalon A.N → 0.(N+1).0 | un commit par version ; la conception est un livrable à part |

## 5. Format v2, à l'octet

Le format v1 (Ardoise 0.1 à 0.2) est remplacé par le v2 à partir de la
0.3.0 : la relecture adversariale n° 1 a montré qu'un bloc de radix sans
en-tête pouvait être désigné depuis plusieurs positions (une image de
256 Kio faisait consommer plus de 4 Gio à `check`). Un lecteur v2 refuse un
volume v1 (`Unsupported`) ; aucun volume v1 n'a été distribué, il n'y a
pas de conversion.

### 5.1 Conventions

- Tous les entiers sont **petit-boutistes**, non signés.
- Un bloc fait **4 096 octets** ; le bloc `n` commence à l'octet `4096 × n`
  du volume.
- Tout champ « réservé » vaut zéro ; un lecteur v2 **refuse** un réservé non
  nul. Un écrivain futur qui s'en sert lève un bit de fonctionnalité (5.4)
  ou change de version.
- CRC32C : polynôme de Castagnoli réfléchi `0x82F63B78`, valeur initiale
  `0xFFFFFFFF`, inversion finale (RFC 3720, annexe B.4). Une **somme** est
  un champ de 64 bits : CRC32C dans les 32 bits bas, 32 bits hauts nuls
  (algorithme 1). C'est une somme de **détection d'erreurs**, pas
  d'authentification (5.14).
- Les heures sont des nanosecondes UTC depuis 1970-01-01 (`u64`).
- Un identifiant d'objet est un entier de 48 bits : 1 ≤ id < 2⁴⁸.
- **Naissances** : un bloc écrit à la génération `g` ne désigne que des
  blocs nés au plus tard à `g` ; tout pointeur et toute étendue portent une
  naissance ≤ celle du bloc qui les contient (≤ la génération montée pour
  ceux du superbloc). Un enfant plus jeune que son parent est refusé
  (`BadBirth`).

### 5.2 Disposition

| Bloc | Contenu |
|---|---|
| 0 | superbloc, case 0, primaire |
| 1 | superbloc, case 1, primaire |
| N − 2 | superbloc, case 0, miroir |
| N − 1 | superbloc, case 1, miroir |
| autres | blocs de métadonnées et de données, désignés depuis le superbloc |

`N` est le nombre de blocs du **volume** (champ `total_blocks`),
64 ≤ N ≤ 2⁴⁰ ; il est **au plus** la taille de la partition. Agrandir la
partition laisse le volume à sa taille et lisible : ses miroirs restent
aux blocs N − 2 et N − 1, les blocs au-delà de N n'appartiennent à rien
(relecture n° 1, I6). Les agrandir sera un acte d'écriture (après A.2).

Une génération paire s'écrit dans la case 0 (blocs 0 et N − 2), une
impaire dans la case 1 (blocs 1 et N − 1).

### 5.3 Genres de blocs

| Code | Genre | En-tête | Désigné par |
|---|---|---|---|
| 1 | superbloc | propre (5.4) | position fixe |
| 2 | table des objets (radix) | 32 octets (5.6) | pointeur |
| 3 | nœud d'objet | 32 octets | pointeur (feuille du radix) |
| 4 | nœud d'arbre d'étendues | 32 octets | pointeur |
| 5 | nœud d'arbre de dossier | 32 octets | pointeur |
| 6 | carte d'espace (radix) | 32 octets | pointeur |
| 7 | bloc de bits de la carte | 32 octets | pointeur (feuille du radix) |
| 8 | données | aucun | étendue (5.8) |

Tout bloc de métadonnées porte l'en-tête : il dit **où** il se trouve dans
sa structure (objet propriétaire ou position), si bien qu'un même bloc ne
peut être bien formé qu'à un seul endroit.

### 5.4 Superbloc (4 096 octets)

| Octets | Champ | Règle |
|---|---|---|
| 0..8 | signature | `41 52 44 4F 49 53 45 00` (`ARDOISE\0`) |
| 8..10 | version | 2 |
| 10 | algorithme de somme | 1 = CRC32C |
| 11 | case | 0 ou 1 ; égale `génération mod 2` et la position lue |
| 12 | copie | 0 primaire, 1 miroir ; égale la position lue |
| 13 | copies des métadonnées | 1 (Q-A3 ; 2 réservé) |
| 14..16 | réservé | 0 |
| 16..20 | taille de bloc | 4 096 |
| 20..24 | fonctions **incompatibles** | bit 0 (`ENCRYPTION`, 0.19.0) : le volume chiffre des domaines et porte la table des clés (objet 4, 5.13) ; bit 1 (`DATES`, 0.20.0) : des nœuds portent des dates UTC (drapeau `DATED`, 5.9), posé à chaque validation par un écrivain 0.20.0 ; tout autre bit : volume refusé |
| 24..28 | fonctions **compatibles en lecture seule** | bit 0 (`RO_COMPAT_OBJECT_COUNTS`, 0.18.0) : chaque domaine autre que le système compte ses objets (5.11) ; posé par toute validation d'un écrivain 0.18.0 |
| 28..32 | fonctions **compatibles** | bits connus : aucun en v2 |
| 32..40 | `total_blocks` | 64 ≤ N ≤ 2⁴⁰, N ≤ taille de la partition |
| 40..48 | génération | ≥ 1 |
| 48..64 | UUID du volume | quelconque |
| 64..96 | pointeur de la table des objets | genre 2 (5.5), niveau ≤ 6 |
| 96..128 | pointeur de la carte d'espace | genre 6, niveau ≤ 6, `127^(niveau+1) × 32 512 ≥ N` |
| 128..136 | prochain identifiant d'objet | 16 ≤ x ≤ min(2⁴⁸, `127^(niveau de la table + 1)`) |
| 136..144 | heure de la validation | ns UTC |
| 144..152 | blocs réservés | ≤ N / 2 (5.11) |
| 152..160 | blocs utilisés | ≤ N ; égal au nombre de bits à 1 de la carte |
| 160..4088 | réservé | 0 |
| 4088..4096 | somme | CRC32C des octets 0..4088 |

**Bits de fonctionnalité** (relecture n° 1, I4 et m11 ;
modèle d'ext4) :

- *incompatible* : un lecteur qui ne connaît pas le bit ne peut rien lire
  sans se tromper ; il **refuse le volume entier** (`Unsupported`) ;
- *compatible en lecture seule* : un lecteur qui l'ignore lit juste, mais
  écrire détruirait ce que le bit décrit ; il monte en **lecture seule**
  (`Superblock::read_only_features`) ;
- *compatible* : rien de ce qu'un lecteur v2 vérifie ne change ; il l'ignore.
  Un écrivain qui ne le connaît pas l'**efface** à sa première validation,
  signalant au logiciel qui le connaît que ses données annexes ne sont plus
  à jour.

Une structure qui changerait ce que vérifie un lecteur v2 (instantanés : la
carte de bits ne suffit plus à dire qu'un bloc est libre ; chiffrement :
étendues de 72 octets) est un bit incompatible, jamais une nouvelle
signification d'un champ existant.

**Choix de la génération (montage).** Dans cet ordre :

1. lire les primaires 0 et 1 ; une copie est **valide** si sa somme est
   juste et si chaque règle du tableau est respectée à cette position ;
2. pour chaque `total_blocks` distinct des primaires valides (la taille de
   la partition s'il n'y en a aucune), lire les miroirs N − 2 et N − 1 de
   ce volume ;
3. si une copie lue a une somme juste et la signature mais une **version**
   autre que 2 ou un bit **incompatible** inconnu, refuser le volume entier
   (`Unsupported`) : un logiciel plus récent l'a écrit, et se replier sur
   une génération plus ancienne pour y écrire détruirait la plus récente ;
4. retenir la génération la plus haute parmi les copies valides ; à
   égalité, la première lue (primaires d'abord) ;
5. aucune copie valide : `NoValidSuperblock`.

Une copie qui enfreint **une** règle du tableau (réservés, blocs utilisés,
réserve, pointeurs, prochain identifiant, couverture de la carte, case,
copie…) n'est pas valide : aucun écrivain v2 correct ne l'a écrite, elle
est traitée comme abîmée, et le montage retient la meilleure autre copie,
même plus ancienne. Le montage ne lit **pas** les arbres : une copie valide
dont la table ou la carte est illisible est retenue quand même, et chaque
lecture qui y passe rend `Corrupted` en désignant le bloc ; il n'y a pas de
repli sur une génération plus ancienne à cause d'un arbre abîmé (le
repli rendrait silencieusement un état antérieur à un lot validé ; `check`
le signale, la réparation est un acte explicite).

Une copie valide de même génération et de contenu différent, ou un miroir
en retard sur son primaire, est **signalé** (rapport de montage) ; la
réparation se fait au lot suivant (A.2). La génération `2⁶⁴ − 1` est la
dernière : un écrivain refuse de valider au-delà et monte en lecture seule.

### 5.5 Pointeur (32 octets)

| Octets | Champ | Règle |
|---|---|---|
| 0..8 | bloc | 0 = pointeur nul (alors les 32 octets sont nuls) ; sinon hors des quatre superblocs et < N |
| 8..16 | génération de naissance | 1 ≤ naissance ≤ naissance du parent (5.1) |
| 16..24 | somme | CRC32C du bloc désigné (4 096 octets) |
| 24 | genre | genre du bloc désigné (5.3) : 2 à 7 |
| 25 | niveau | 0 pour un nœud d'objet ou un bloc de bits ; sinon niveau du nœud désigné |
| 26..32 | réservé | 0 |

Le lecteur vérifie, avant d'utiliser le contenu d'un bloc : la somme, le
genre attendu à cet endroit, le niveau attendu (exactement celui du parent
moins un), la naissance, puis l'accord de l'en-tête avec le pointeur et
avec la position (5.6).

### 5.6 En-tête des blocs de métadonnées (32 octets, genres 2 à 7)

| Octets | Champ | Règle |
|---|---|---|
| 0 | genre | égal au genre du pointeur |
| 1 | niveau | égal au niveau du pointeur |
| 2..4 | réservé | 0 |
| 4..8 | nombre d'entrées | selon le genre ; ≥ 1 pour les genres 2, 6, 7 |
| 8..16 | objet ou position | genres 3, 4, 5 : identifiant de l'objet propriétaire ; genres 2 et 6 : position (5.7) ; genre 7 : indice de la feuille |
| 16..24 | génération d'écriture | égale à la naissance du pointeur |
| 24..32 | réservé | 0 |

### 5.7 Table des objets (radix) et carte d'espace

**Table des objets.** Blocs de genre 2 : l'en-tête, puis 127 pointeurs de
32 octets (octets `32 + 32 i`). La hauteur `h` (1 à 7) vaut `niveau de la
racine + 1` ; un identifiant `id < 127^h` s'écrit en base 127, du chiffre
le plus fort (entrée de la racine) au plus faible (entrée du bloc de niveau
0) : au niveau `l`, le chiffre est `(id / 127^l) mod 127`. La **position**
d'un bloc est le plus petit identifiant qu'il couvre : 0 pour la racine,
`p + i × 127^l` pour l'enfant `i` d'un bloc de position `p` et de niveau
`l ≥ 1`. Une entrée d'un bloc de niveau `l ≥ 1` désigne un bloc de genre
2 et de niveau `l − 1` ; une entrée de niveau 0 désigne un nœud d'objet
(genre 3, niveau 0) dont l'en-tête porte l'identifiant `p + i`. Le
« nombre d'entrées » de l'en-tête égale le nombre d'entrées non nulles,
au moins 1 : un sous-arbre vide est un pointeur nul, jamais un bloc vide.
Un identifiant ≥ `127^h` ou ≥ « prochain identifiant » n'existe pas.
L'entrée 0 de la table est toujours nulle.

**Carte d'espace.** Même radix (genre 6, positions en indices de feuille) ;
ses feuilles sont des blocs de bits (genre 7) : l'en-tête (objet = indice
`f` de la feuille, nombre d'entrées = nombre de bits à 1, au moins 1), puis
32 512 bits aux octets `32..4096`. Le bit `b` (octet `32 + b / 8`, bit
`b mod 8`, du poids faible) de la feuille `f` vaut 1 si le bloc
`32 512 × f + b` est alloué. Une feuille absente vaut « tous libres » ; une
feuille d'indice ≥ `ceil(N / 32 512)` est refusée. Les blocs ≥ N valent 0 ;
les quatre superblocs valent 1.

Coût de l'en-tête : une entrée de radix sur 128 et 256 bits sur 32 768,
moins de 1 % ; il rend tout partage de bloc de radix visible à la lecture
même (une position, un bloc) et borne `check` (section 7).

### 5.8 Étendue (32 octets)

| Octets | Champ | Règle |
|---|---|---|
| 0..4 | bloc logique | premier bloc du fichier couvert |
| 4..6 | longueur | 1 à 16 blocs |
| 6..8 | drapeaux | 0 ; 1 = étendue scellée de 72 octets, sous `ENCRYPTION` (0.19.0, 5.13) ; autres bits refusés |
| 8..16 | bloc physique | l'étendue entière est dans le volume, hors superblocs |
| 16..24 | naissance | 1 ≤ naissance ≤ génération d'écriture du bloc qui la contient |
| 24..32 | somme | CRC32C des `longueur × 4096` octets |

Les étendues d'un fichier sont triées par bloc logique, sans
chevauchement logique ; aucune ne dépasse `ceil(taille / 4096)` ; une
plage sans étendue est un **trou** et se lit en zéros. Deux étendues ne
partagent aucun bloc physique, ni entre elles ni avec une métadonnée
(vérifié par `check`). La longueur bornée à 16 blocs borne aussi la
lecture : vérifier 4 Kio coûte au plus 64 Kio lus.

### 5.9 Nœud d'objet (genre 3, un bloc)

En-tête (5.6, objet = identifiant, nombre d'entrées = nombre d'étendues en
rangement 1, sinon 0), puis :

| Octets | Champ | Règle |
|---|---|---|
| 32 | genre d'objet | 1 fichier, 2 dossier, 3 table des domaines, 4 table des clés (0.19.0) |
| 33 | rangement | 0 en ligne, 1 liste d'étendues, 2 arbre d'étendues, 3 arbre de dossier |
| 34..36 | drapeaux | 0 ; bit 0 (`ENCRYPTED`, 0.19.0) : contenu chiffré pour un fichier, sous `ENCRYPTION` (5.13) ; noms chiffrés pour un dossier ordinaire (0.21.0) ; bit 1 (`DATED`, 0.20.0) : création et modification sont des heures UTC, sous `DATES` seulement (5.9.1) ; tout autre bit refusé |
| 36..40 | domaine | indice dans la table des domaines |
| 40..48 | taille | octets (fichier, table) ; entrées (dossier) |
| 48..56 | création | `DATED` : ns UTC, 0 = inconnue ; sinon heure d'avant 0.20.0, rendue inconnue (5.9.1) |
| 56..64 | modification | `DATED` : ns UTC, 0 = inconnue, sans ordre imposé ; sinon ≥ création, rendue inconnue |
| 64..72 | parent | identifiant du dossier parent ; 0 pour la racine et les objets 1 et 3 |
| 72..80 | blocs comptés | blocs dont l'objet est le père : nœud, données, nœuds d'arbre |
| 80..96 | nonce de l'objet | 0 en clair ; non nul et aléatoire pour un objet `ENCRYPTED` (dérivation de la clé du fichier, ou de la clé des noms du dossier, 5.13) |
| 96..3168 | charge | 3 072 octets, selon le rangement |
| 3168..4096 | réservé | 0 |

Rangements :

- **0, en ligne** (fichier, table) : taille ≤ 3 072, octets `96..96+taille`,
  le reste de la charge à zéro.
- **1, liste d'étendues** (fichier, table) : 0 à 96 étendues de 32 octets
  au début de la charge, le reste à zéro ; taille > 3 072 (aucune étendue :
  un fichier creux).
- **2, arbre d'étendues** (fichier, table) : charge `0..32` = pointeur
  racine (genre 4), le reste à zéro ; taille > 3 072.
- **3, arbre de dossier** (dossier seulement) : charge `0..32` = pointeur
  racine (genre 5), nul pour un dossier vide (alors taille = 0).

Genres et rangements : un fichier et la table prennent 0, 1 ou 2 ; un
dossier prend 3. Taille d'un fichier ≤ 2³² × 4 096 octets (au plus 2³²
blocs, cohérent avec le bloc logique de 32 bits des étendues) ; d'un
dossier ≤ 65 536. Pointeurs et étendues de la charge sont nés au plus tard
à la génération d'écriture du nœud.

#### 5.9.1 Dates (0.20.0)

Chaque fichier et chaque dossier portent une date de **création** et une
date de **modification** (contenu ou entrées), en nanosecondes UTC depuis
1970. Pas de date d'accès : la tenir ferait de chaque lecture une
écriture.

- **Source de l'heure** : l'horloge UTC de Basalte (`clock_now(1)`), que le
  chargeur transmet au noyau. Sans elle (Basalte rend `NotSupported`),
  `ardoised` le dit au journal (« no UTC time, dates written are
  unknown ») et écrit 0 : **inconnue**, jamais une date inventée (ni
  l'heure depuis le démarrage, ni « la précédente + 1 »). L'outil `ardoise`
  prend l'heure UTC de l'hôte ; `mkfs` date le volume construit de
  `BuildOptions::time` (0 : inconnue).
- **Ordre** : aucun sous `DATED`. Une horloge remise en arrière (fuseau,
  réglage, pile de l'horloge vide) est suivie telle quelle : la
  modification peut précéder la création, ce n'est pas une corruption.
- **Format versionné** : drapeau `DATED` du nœud (bit 1) sous la fonction
  incompatible `DATES` (bit 1). Un nœud `DATED` sur un volume sans `DATES`
  est refusé (`DatesWithoutFeature`) ; un lecteur d'avant 0.20.0 refuse un
  volume `DATES` au lieu de lire comme des dates ce qui n'en serait pas.
- **Migration paresseuse** : un volume d'avant 0.20.0 se monte tel quel ;
  l'écrivain y pose `DATES` à sa première validation. Un nœud d'avant
  (sans `DATED`) garde sa règle (modification ≥ création) et ses heures
  sont rendues **inconnues** : les écrivains d'avant y mettaient l'heure
  monotone depuis le démarrage, pas une date. Modifié, il devient `DATED` :
  création inconnue (0), modification = l'heure du moment.

### 5.10 Arbres B+ (genres 4 et 5)

Un nœud de niveau 0 est une feuille ; un nœud de niveau `l ≥ 1` a des
enfants de niveau `l − 1`. Profondeur ≤ 8 (niveau de la racine ≤ 7). Les
clés d'un nœud sont **strictement croissantes**. La clé `i` d'un nœud
interne **égale** la première clé du sous-arbre `i`, et tout le sous-arbre
`i` est dans `[clé i, clé i+1)` ; le sous-arbre 0 commence exactement à la
borne reçue du parent (relecture n° 1, m10 : une seule forme d'arbre par
contenu). Une feuille a au moins une entrée, un nœud interne **au moins
deux** (un nœud interne à un seul enfant n'ajoute qu'un niveau, et laissait
un arbre de 8 niveaux pour une seule feuille). Les en-têtes portent
l'objet propriétaire.

**Arbre d'étendues (genre 4).** Feuille : `nombre` étendues (5.8) à partir
de l'octet 32, au plus 127. Interne : entrées de 40 octets
`{bloc logique u32, réservé u32, pointeur}`, au plus 101.

**Arbre de dossier (genre 5).** Les entrées sont de longueur variable,
serrées à partir de l'octet 32, sans dépasser le bloc ; le reste du bloc
est à zéro. Feuille : `{objet u64, genre u8, longueur du nom u16, nom}`
(11 + longueur octets). Interne : `{longueur du nom u16, nom, pointeur}`
(34 + longueur octets). La longueur tient sur 16 bits pour qu'un nom
chiffré et rempli (jusqu'à 312 octets, 5.13) entre dans une entrée sans
nouveau format ; toute longueur au-delà de 255 est refusée, sauf un nom
scellé (88 à 312 octets par pas de 32) dans un dossier `ENCRYPTED`
(0.21.0). La clé est le **nom**, ordonné octet par octet. Le
genre d'une entrée (1 fichier, 2 dossier) égale celui du nœud désigné ;
l'objet est ≥ 16. Le nombre total d'entrées d'un dossier égale sa taille.

Noms : 1 à 255 octets, UTF-8 valide, sans `/` ni NUL, différents de `.` et
de `..`. Deux noms sont égaux si leurs octets le sont (aucune
normalisation : deux noms visuellement proches restent distincts, c'est
l'affichage qui échappe).

### 5.11 Objets réservés, domaines, réserve

| Objet | Rôle |
|---|---|
| 1 | table des domaines (genre d'objet 3) : suite d'enregistrements de 128 octets, indice = numéro de domaine |
| 2 | dossier racine (genre 2, parent 0) |
| 3 | table des instantanés : **nul** en v2 (Q-A4) |
| 4 | table des clés (genre 4, domaine 0), sous `ENCRYPTION` seulement (0.19.0, 5.13) |
| 5 à 15 | réservés, nuls |
| ≥ 16 | objets ordinaires |

Enregistrement de domaine (128 octets) :

| Octets | Champ | Règle |
|---|---|---|
| 0..8 | limite | blocs ; `u64::MAX` = sans limite |
| 8..16 | usage | blocs comptés ; ≤ limite |
| 16..24 | utilisateur | identité attribuée par `permd` ; 0 pour le système |
| 24..32 | application | identité attribuée par `permd` ; 0 pour le système |
| 32 | genre | 0 système, 1 `config`, 2 `cache`, 3 `data`, 4 `user` |
| 33 | chiffrement | 0 = aucun ; 1 = XChaCha20-Poly1305 (0.19.0, 5.13), jamais pour le domaine 0 ; autre : refusé |
| 34..36 | réservé | 0 |
| 36..40 | version de clé | 0 en clair ; celle de la clé maîtresse pour un domaine chiffré, égale à celle des emplacements de la table des clés (5.13) ; son bit 31 dit, depuis la 0.21.8, que les comptes du volume sont liés à leur client (la première version d'un volume activé depuis est `0x8000_0001`, `1` avant) |
| 40..48 | limite d'objets (0.18.0) | fichiers et dossiers ; `u64::MAX` = sans limite ; 0 pour le système |
| 48..56 | objets (0.18.0) | fichiers et dossiers du domaine ; ≤ limite d'objets ; 0 pour le système, qui ne compte pas les siens |
| 56..128 | réservé | 0 |

**Objets comptés (0.18.0).** Chaque domaine autre que le système compte
ses fichiers et dossiers et les limite (`QuotaExceeded` au-delà, sans
effet) : création, suppression, fichier qui entre dans le domaine ou en
sort par un renommage, objet rangé ailleurs (`set_domain`,
`move_to_domain`). Le compte est écrit dans la même génération que les
objets ; `check` le recompte sur un volume qui porte le bit 0 des
fonctions compatibles en lecture seule. Un volume d'avant ne le porte
pas : s'il n'a que le domaine système, ses comptes sont justes (tous
nuls) et la première validation pose le bit ; s'il a d'autres domaines,
leurs objets n'ont jamais été comptés, et il se monte en lecture seule.
Un lecteur d'avant 0.18.0 lit un volume qui porte le bit, ne l'écrit pas.
La construction (`mkfs`) ne pose pas le bit : son image n'a que le
domaine système, et les vecteurs figés restent ceux d'avant.

**Place gardée (0.18.0).** Un écrivain peut garder la place d'un domaine
(`FsWriter::guard`, en mémoire, redit à chaque montage) : ce qui grandit
dans un autre domaine que le système laisse libres, en plus de ce que la
classe de l'opération garde (plancher, réserve), deux fois la limite de
chaque domaine gardé. Deux fois : une validation peut récrire tout ce que
le domaine tient (copie sur écriture : l'ancien n'est rendu qu'après) et
le faire grandir jusqu'à sa limite. Le domaine système n'est pas tenu
par la place gardée, ni une libération. C'est ce qui permet à
`ardoised` de garder la place des dossiers privés (protocole, 2.2.1).

Le couple **(utilisateur, application)** est l'identité du domaine : un
domaine de quota par utilisateur × application, et plus tard une clé par
le même couple, sans nouveau format (5.13). Le domaine 0 est le système :
genre 0, utilisateur 0, application 0, limite `u64::MAX` ; aucun autre
domaine n'est de genre 0 (`BadSystemDomain`). La taille de la table est un
multiple de 128, au moins 128 et au plus 4 Mio (32 768 domaines). Tout
objet ordinaire désigne un domaine existant.

Réserve (Q-A2) : `r = min(max(2 % de N, 4 096), 262 144, N / 8)` blocs
(16 Mio ≤ r ≤ 1 Gio sur un volume d'au moins 128 Mio). Hors du domaine
système, ce qui ne libère ni ne raccourcit rien la laisse libre.

**Plancher des libérations.** La réserve ne suffit pas à tenir « une
suppression passe toujours » : le domaine système, celui de la racine et
donc de tout ce que l'outil écrit, peut y puiser jusqu'au dernier bloc, et
une libération s'écrit par copie sur écriture comme le reste — il lui faut
des blocs libres avant d'en rendre (relecture n° 2, C1 : un volume rempli
refusait à jamais toute suppression). Le plancher est la part de l'espace
libre fermée à **tout** ce qui ne libère rien, domaine système compris. Il
borne par excès ce qu'alloue la validation d'**une** suppression :

| Terme | Blocs |
|---|---|
| le dossier : son nœud, une feuille, ses nœuds internes | 2 + max(1, r / 8) |
| la table des objets : chemins de l'objet, de son dossier et de la table des domaines, racine commune | 3 × (hauteur − 1) + 1 |
| la carte d'espace, réécrite en entier | feuilles + nœuds de radix |
| les blocs de la carte qui n'existent pas encore (une validation peut les faire naître sans que rien ne les ait comptés) | carte − (niveau de la racine + 2) |
| la table des domaines : son nœud, et hors du nœud deux blocs de données et son arbre d'étendues | 1, ou min(blocs, 2) + arbre + 1 |

Soit 7 blocs sur un volume de 64 blocs, 582 (2,3 Mio) sur 4 Gio, environ
49 400 (193 Mio, 0,02 %) sur 1 Tio. S'y ajoute, tant qu'elle attend, la
croissance des métadonnées de la validation en cours : les nœuds de la
table des objets sur le chemin des identifiants neufs (niveau gagné, nœud
vidé qui renaît) et les blocs de plus de la table des domaines.

Trois classes d'opérations (6.1) :

- une **libération** — retirer une entrée d'un dossier, supprimer un objet,
  tronquer un fichier à zéro — n'est jamais refusée faute de place à
  l'opération et ne garde rien, pourvu que l'objet qu'elle modifie ne
  grossisse pas (retirer la première entrée d'une feuille peut allonger
  une clé et coûter un nœud interne au dossier) et que son dossier tienne
  dans ce que le plancher prévoit ; sinon elle garde le plancher ;
- un **raccourcissement** (troncature à une taille non nulle) garde le
  plancher : il ouvre la réserve, pas le plancher, parce qu'il réécrit
  l'arbre d'étendues du fichier, sans borne ;
- **tout le reste** garde le plancher dans le domaine système, et le plus
  grand du plancher et de la réserve dans les autres.

Pour que le terme du dossier soit une borne, un dossier ne grandit pas
au-delà de max(1, r / 8) nœuds internes (`NoSpace`) : 512 sur un volume de
4 Gio, plus que ses 65 536 entrées n'en demandent sauf noms tous très
longs ; 1 sur un volume de 64 blocs. Pour que celui de la table des
domaines en soit une, elle s'écrit en étendues d'**un bloc** : changer un
usage réécrit un bloc, pas un granule de seize, et aucune fragmentation ne
change sa forme entre l'opération et la validation.

Ce qui est garanti : dès qu'une génération validée a laissé le plancher
libre, toutes les suivantes le laissent, et sur un tel volume la
suppression d'un fichier ou d'un dossier vide, ou la troncature d'un
fichier à zéro, **validée seule**, ne répond jamais `NoSpace`. Ce qui ne
l'est pas : plusieurs libérations dans une même validation (leurs coûts
s'ajoutent ; chacune seule passe) ; une suppression qui fait grossir
l'index de son dossier (elle garde le plancher comme une écriture) ; un
volume **construit** plus plein que son plancher (`mkfs --blocks` au plus
juste : le rapport de construction donne le plancher, l'outil le dit, et
un tel volume est fait pour être lu) ; un volume écrit par une version
antérieure à 0.4.2 et déjà plein.

### 5.12 Limites

| Grandeur | Limite | Constante |
|---|---|---|
| Volume | 64 à 2⁴⁰ blocs (4 Pio) | `MIN_VOLUME_BLOCKS`, `MAX_VOLUME_BLOCKS` |
| Objets créés sur la vie du volume | 2⁴⁸ − 16 (890 ans à 10 000 créations par seconde ; le v1 en permettait 2⁴⁰, 3,5 ans) | `OBJECT_ID_LIMIT` |
| Fichier | 2³² blocs (16 Tio) ; en pratique, la mémoire en attente de l'écrivain borne la retouche d'un gros fichier (6.1.1) | `MAX_FILE_BLOCKS` |
| Étendue | 16 blocs | `MAX_EXTENT_BLOCKS` |
| Données en ligne | 3 072 octets | `MAX_INLINE` |
| Étendues dans le nœud | 96 | `MAX_NODE_EXTENTS` |
| Entrées d'un bloc de radix | 127 | `RADIX_FANOUT` |
| Hauteur du radix | 7 | `MAX_RADIX_HEIGHT` |
| Bits d'une feuille de la carte | 32 512 | `BITMAP_BITS` |
| Profondeur d'un arbre B+ | 8 | `MAX_TREE_DEPTH` |
| Nom | 1 à 255 octets (stockés : 312 réservés aux noms chiffrés, 5.13) | `MAX_NAME_LEN` |
| Entrées d'un dossier | 65 536 | `MAX_DIR_ENTRIES` |
| Domaines | 32 768 (table de 4 Mio) | `MAX_DOMAINS` |

### 5.13 Chiffrement authentifié (étape 1 en 0.19.0, étape 2 en 0.21.0)

**Depuis 0.19.0**, le contenu des fichiers des domaines chiffrés l'est
(note de conception [`2026-12-22-chiffrement-au-repos.md`](2026-12-22-chiffrement-au-repos.md),
§12 pour ce qui est livré). Sous le bit incompatible 0 : drapeau
`ENCRYPTED` et nonce d'objet sur les nœuds de fichier, étendues de 72
octets (drapeau 1), données en ligne scellées (3 032 octets au plus,
chiffré ‖ nonce ‖ étiquette), domaines à l'algorithme 1
(XChaCha20-Poly1305, Onyx) et à la version de la clé maîtresse, table des
clés en objet 4 (huit emplacements de 128 octets : phrase par Argon2id, ou
clé de secours par HKDF, qui enveloppent la clé maîtresse ; les clés de
domaine et de fichier en sont dérivées, jamais écrites). Les données
associées d'une étendue lient « ardoise.extent.v1 », l'UUID, le domaine,
la version de clé, l'objet, le bloc logique et la longueur ; celles des
données en ligne, « ardoise.inline.v1 » et la position 0. Sans clé,
`check` vérifie la forme et les sommes du chiffré ; la lecture d'un
fichier chiffré est refusée (`Locked`) avant toute lecture au-delà de son
nœud.

**Depuis 0.21.0**, les noms des dossiers créés dans un domaine chiffré le
sont aussi (note, §13), et le compte commun de `home` est chiffré sur un
volume chiffré. La construction est celle du paragraphe « Noms chiffrés »
ci-dessous, tranchée avec Onyx : hachage à clé puis XChaCha20-Poly1305 à
nonce rangé.

Ce que réservait le v2 avant 0.19.0 :


La conception « utilisateurs et connexion » demande, plus tard, un
chiffrement **authentifié** par couple utilisateur × application. Le v2 ne
chiffre rien ; il réserve, et refuse tant qu'il ne sait pas les lire :

| Réservation | Où | En v2 | Pourquoi |
|---|---|---|---|
| bit 0 des fonctions incompatibles (`ENCRYPTION`) | superbloc, octet 20 | refusé (`Unsupported`) | un lecteur sans le chiffrement ne doit ni lire du chiffré comme du clair, ni écrire dans un volume chiffré |
| bit 0 des drapeaux d'objet (`ENCRYPTED`) | nœud, octets 34..36 | refusé (`BadFlags`) | dire, objet par objet, quel contenu (fichier) ou quels noms (dossier) sont chiffrés : un volume mêle système en clair et domaines chiffrés |
| nonce de l'objet, 16 octets | nœud, octets 80..96 | refusé (`NonZeroReserved`) | aléa propre à l'objet : entrée de la dérivation de sa clé (fichier) et du hachage à clé de ses noms (dossier) ; **pas** la source des nonces des étendues |
| longueur des noms stockés, 16 bits | entrées de dossier (5.10) | ≤ 255 seulement (`BadName`) | un nom chiffré, rempli, avec son nonce et son étiquette, fait jusqu'à 312 octets |
| identité (utilisateur, application) | domaine, octets 16..32 | utilisée (quotas) | la clé d'un domaine se **dérive** de la clé de l'utilisateur et de l'application : elle n'est jamais écrite sur le disque |
| algorithme de chiffrement | domaine, octet 33 | 0 seulement (`UnknownCipher`) | nommer la primitive (AEAD auditée) par domaine |
| version de clé | domaine, octets 36..40 | 0 seulement (`UnknownCipher`) | rotation : quelle génération de la clé dérivée |

**Étendue chiffrée — décidé le 2026-12-11 (défini sous le bit
`ENCRYPTION`).** Les étendues des objets chiffrés font **72 octets** : les
32 de 5.8, puis un **nonce de 24 octets tiré de l'aléa** à chaque écriture
de l'étendue (XChaCha20-Poly1305, nonce de 192 bits : collision négligeable
même après 2⁶⁴ écritures), puis l'**étiquette d'authentification de 16
octets**. Le nonce est **rangé, jamais dérivé** : la sûreté ne dépend
d'aucune garantie « aucune réécriture ne réutilise un nonce » (ni retour
en arrière d'une génération après une panne, ni image copiée, ni
instantané remonté) ; sans entropie, l'écriture est refusée (Onyx, I5). Une
étendue est l'**unité authentifiée** : sa longueur reste bornée à 16 blocs
(64 Kio) ; ses données associées lient l'étendue à son volume, son
domaine, son objet et son bloc logique (une étendue déplacée est
refusée). Coûts, en octets :

| Grandeur | En clair | Chiffré |
|---|---|---|
| une étendue | 32 | 72 (+40 : nonce 24, étiquette 16) |
| étendues dans le nœud | 96 (6 Mio de fichier sans arbre) | 42 (2,6 Mio) |
| étendues par feuille d'arbre | 127 | 56 |
| données en ligne | 3 072 | 3 032 (nonce et étiquette en fin de charge) |
| fichier de 1 Mio (16 étendues) | 512 octets d'étendues, dans le nœud | 1 152, dans le nœud : aucun bloc de plus |
| fichier de 1 Gio (16 384 étendues) | 130 feuilles (520 Kio) | 293 feuilles (1,14 Mio) : +0,06 % du contenu |

Une réécriture partielle (4 Kio au milieu d'une étendue de 16 blocs)
relit, déchiffre, rechiffre sous un nonce neuf et réécrit toute
l'étendue, jusqu'à 16 fois l'écriture demandée ; un écrivain peut tailler
plus court les étendues des fichiers réécrits au hasard (le format permet
1 à 16 blocs). Les nœuds internes des arbres d'étendues ne changent pas
(ils désignent des métadonnées, non chiffrées par l'étendue).

**Noms chiffrés — réservé le 2026-12-11, livré en 0.21.0 (défini sous le
bit `ENCRYPTION`).** Un dossier dont le nœud
porte le drapeau `ENCRYPTED` a des noms chiffrés : le drapeau d'objet
vaut, pour un dossier, « noms chiffrés », pour un fichier, « contenu
chiffré ». Un seul bit suffit : un dossier chiffré aux noms en clair, ou
l'inverse, n'a pas de sens dans un domaine chiffré, et un bit de plus
ouvrirait des états à refuser. En v2, ce drapeau est refusé (`BadFlags`).
Ce qui est fixé dès le v2, quelle que soit la construction :

- **Place** : la longueur d'un nom stocké tient sur 16 bits ; un nom
  stocké chiffré fait au plus **312 octets** = hachage à clé (16) ‖ nonce
  (24) ‖ nom rempli au multiple de 32 octets (32 à 256) ‖ étiquette (16).
  Une construction déterministe sans nonce (SIV) n'en prend que 48 à 272.
- **Recherche** : la clé de l'arbre B+ est le nom **stocké**, ordonné
  octet par octet, et commence par un **hachage à clé du nom clair**
  (16 octets) sous une clé de noms dérivée de la clé de domaine et le
  nonce du dossier : la recherche par nom reste en `O(log n)` sans révéler
  le nom, et l'égalité de deux noms dans deux dossiers ne fuit pas.
  Dans un même dossier, le hachage est déterministe : deux images du
  dossier montrent le même hachage pour le même nom (note du
  chiffrement, §13.3).
  **Choisi (0.21.0)** : hachage à clé (HKDF-SHA-512, « ardoise.name-hash.v1 »)
  suivi d'un XChaCha20-Poly1305 à nonce aléatoire rangé, l'option des
  étendues ; clé des noms : HKDF-SHA-512 (« ardoise.names-key.v1 ») de la
  clé du domaine, salée par l'UUID, liée au nonce du dossier ; données
  associées : UUID, domaine, dossier, objet désigné, genre, hachage. SIV
  (RFC 5297) écarté : il aurait demandé une primitive de plus.
- **Validité sans clé** : longueur conforme à la construction, ordre et
  unicité des noms stockés ; avec la clé, l'étiquette authentifie le nom et
  le nom clair suit les règles de 5.10.
- **Sans la clé**, un lecteur (`check`, un administrateur, un autre
  système) voit des noms **opaques** (affichés par exemple en base64url du
  nom stocké), les genres, les tailles des fichiers et le nombre d'entrées
  des dossiers ; il peut **parcourir, vérifier et supprimer** (une
  suppression désigne l'entrée par son nom stocké ; l'espace et le quota
  reviennent au domaine) ; il ne peut **jamais lire** un contenu, ni
  créer, ni renommer. **En 0.21.0**, Ardoise verrouillé ne parcourt ni ne
  supprime par nom dans un dossier aux noms chiffrés (`Locked`) : un
  client ne désigne une entrée que par son nom clair ; `check` vérifie
  sans clé la forme, l'ordre et le nombre des noms stockés.
- **Coûts, en octets** : la longueur sur 16 bits coûte 1 octet par entrée
  à tout dossier, chiffré ou non (une feuille de noms de 12 octets passe de
  184 à 176 entrées) ; un nom chiffré de 12 octets prend une entrée de
  feuille de 99 octets au lieu de 23 avec nonce rangé (41 entrées par
  feuille), 59 en SIV (68 entrées) ; l'ordre d'un dossier chiffré est celui
  des hachages, pseudo-aléatoire : l'affichage trie côté client, et un
  parcours repris par curseur reste stable.
- **Ce qui reste visible** sur un disque volé : la forme de l'arborescence,
  le nombre d'entrées, la tranche de 32 octets de chaque nom, la taille et
  les dates des fichiers.

Ce qui est écarté, et pourquoi : une clé enveloppée dans le domaine (la clé
est dérivée, jamais écrite) ; un nonce d'étendue dérivé de l'objet, du bloc
et de la génération (sûr seulement si aucune réécriture ne le réemploie :
retour en arrière après panne, image copiée, instantané) ; une étiquette
par bloc (×16 de place d'étiquettes, aucun gain tant que l'étendue est
l'unité lue) ; des étendues d'un seul bloc (×16 de métadonnées).

### 5.14 Ce que la somme promet, et ce qu'elle ne promet pas

La somme de 64 bits (CRC32C sur 32) **détecte** les erreurs du support,
les écritures déchirées, fantômes ou mal dirigées ; elle n'**authentifie**
rien : M1 la recalcule. Le v1 promettait « passer à une somme
cryptographique sans nouveau format » : promesse **retirée** (relecture
n° 1, I5). Une empreinte de 64 bits, même cryptographique, ne résiste aux
collisions que jusqu'à 2³² essais ; une somme cryptographique utile
(256 bits) demande des pointeurs de 56 octets et des étendues de 56 :
radix à 72 entrées, nœuds à 54 étendues, soit un format nouveau, au coût
d'environ 75 % de métadonnées en plus. L'authenticité des contenus est
l'affaire du chiffrement authentifié (5.13) et de Géode (signatures des
paquets).

### 5.15 Règle de validité, complète

Un volume est **sain** si et seulement si, en plus de chaque règle de
champ ci-dessus :

1. depuis le superbloc monté, chaque bloc est atteint **au plus une fois**
   (pointeur, étendue ou superbloc) : aucun partage, aucun DAG ;
2. la carte d'espace marque **exactement** les blocs atteints (superblocs
   et blocs de la carte compris), et leur nombre égale « blocs utilisés » ;
3. chaque objet présent dans la table a un identifiant 1, 2 ou
   16 ≤ id < « prochain identifiant » ; les objets 1 et 2 sont présents ;
4. chaque objet ordinaire est désigné par **exactement une** entrée de
   dossier, celle du dossier que son champ parent nomme ; la chaîne des
   parents mène à la racine sans cycle ;
5. le nombre d'entrées de chaque dossier égale sa taille ;
6. les blocs comptés d'un objet égalent son nœud, ses données et ses nœuds
   d'arbre ; l'usage d'un domaine égale la somme des blocs comptés de ses
   objets ;
7. chaque objet désigne un domaine existant.

`check` vérifie toutes ces règles en lisant au plus 2 N + 4 096 blocs, avec
une mémoire de travail annoncée et bornée (section 7) ; la lecture d'un
chemin ou d'un fichier vérifie celles qui la concernent (5.5 à 5.10).

## 6. Cohérence après coupure

Rien n'est jamais réécrit en place, sauf les superblocs. Une validation
(lot, génération G + 1) :

1. écrire tous les blocs neufs (données, puis nœuds, du bas vers la
   racine) à des adresses libres dans la génération G ;
2. `flush` ;
3. écrire le superbloc de G + 1 dans sa case **et** son miroir ;
4. `flush` ;
5. seulement alors, rendre réemployables les blocs libérés par G + 1.

Une coupure avant 3 laisse G intacte (les blocs neufs n'étaient désignés
par rien). Une coupure pendant 3 laisse au moins une copie valide de G
(l'autre case n'a pas été touchée) et peut-être une copie valide de G + 1,
dont tous les blocs sont durables depuis 2. Le montage choisit la plus
haute génération valide : G ou G + 1, jamais un mélange. Un échec
d'écriture ou de vidage, ou un disque qui annonce ne pas savoir rendre ses
écritures durables, met le volume en **lecture seule** sans jamais
considérer la génération en cours comme écrite (Q10).

Preuve (A.2, faite en 0.3.3) : un disque simulé (`ardoise-sim`) enregistre
écritures et vidages ; on coupe après **chaque** événement, en explorant
les sous-ensembles d'écritures non vidées qui ont atteint le disque
(réordonnancement permis entre deux vidages) et les écritures déchirées à
512 octets ; à chaque remontage le volume passe `check` sans erreur et son
contenu vaut exactement celui de la génération d'avant ou de celle d'après
selon un modèle de référence indépendant (`ardoise_sim::model`), et celui
d'après dès que la validation a répondu. Pour la suite qui enchaîne chaque
opération du jalon suivie d'une validation, l'énumération est **complète**
(aucune coupure échantillonnée) ; pour les suites tirées au hasard, elle est
échantillonnée, et le test le dit.

« Complète » s'entend **dans ce modèle de disque**, qui a deux limites
dites (relecture n° 2, M3 et M4). Une écriture déchirée y est un
**préfixe** : les `t` premiers secteurs de 512 octets du bloc sont neufs
(`t` de 1 à 7), les suivants anciens ; un disque qui écrirait les secteurs
d'un bloc dans un autre ordre (les secteurs 0 et 5 neufs, les autres
anciens) n'est pas énuméré. Et une seule écriture en attente arrive
déchirée par état, les autres étant perdues ou entières. La défense, elle,
ne dépend pas de la forme de la déchirure — tout bloc est jugé par la
somme rangée dans son pointeur parent, un bloc à moitié neuf est un bloc
faux quel que soit l'ordre de ses secteurs — mais cela est un argument,
pas un essai. Enfin, si le **dernier vidage** d'une validation échoue
(celui qui suit le superbloc), rien n'est promis sur celle des deux
générations que le disque porte : l'appelant reçoit l'erreur, le volume
passe en lecture seule, et le prochain montage dira G ou G + 1 (S3).

Depuis 0.4.1, l'énumération complète couvre aussi un volume de trois
feuilles de carte d'espace dont les blocs de carte sont croisés d'une
feuille à l'autre : sa première validation vide une feuille pendant
qu'elle réécrit la carte et rend aussitôt le bloc qu'elle lui destinait,
seul chemin de la validation qu'aucun volume d'une feuille n'emprunte.

### 6.1 L'écrivain (`FsWriter`)

Un seul écrivain par volume. Il garde la génération validée, montée comme
en lecture, et par-dessus les **objets modifiés** en mémoire ; lire à
travers lui rend l'état en attente. Rien ne touche le disque avant `sync`.

- **Fichier modifié** : sa liste d'étendues est chargée ; une écriture relit
  les étendues des granules de 16 blocs (64 Kio) qu'elle touche, les
  complète et les remplace par des étendues neuves en mémoire. Un trou ne
  coûte rien ; les octets d'un bloc gardé au-delà d'une troncature sont
  remis à zéro avant toute extension (aucune fuite de l'ancien contenu).
  Jusqu'à 3 072 octets, le contenu vit dans le nœud.
- **Dossier modifié** : ses feuilles sont chargées à la demande ; une
  feuille pleine se scinde en deux, une feuille descendue sous la moitié
  fusionne avec une voisine si les deux tiennent dans un bloc, une feuille
  vide disparaît. Les niveaux internes sont reconstruits à chaque
  validation.
- **Comptes exacts à l'opération** : chaque opération calcule les blocs que
  l'objet comptera une fois écrit (nœud, données, nœuds d'arbre), les porte
  à l'usage de son domaine et refuse **sans effet** si la limite du domaine
  (`QuotaExceeded`), l'espace hors réserve (`NoSpace`) ou la mémoire des
  modifications en attente (`PendingLimit`, 64 Mio par défaut) seraient
  dépassés. Les métadonnées comptent comme les données. Ce que chaque
  opération doit laisser libre dépend de sa classe — libération,
  raccourcissement, le reste (5.11) : le plancher des libérations est
  fermé à tout ce qui ne libère rien, la réserve à ce qui ne libère ni ne
  raccourcit rien hors du domaine système. La mémoire comptée est celle
  qui est tenue : supprimer un fichier rend celle de ses écritures en
  attente (512 octets restent comptés par objet touché). L'essai qui le
  prouve (800 Mio écrits puis supprimés sous une borne de 9 Mio) compte
  par un allocateur, fil par fil, ce que tiennent l'écrivain et l'essai :
  au plus 9 Mio ; les tampons d'un fichier supprimé gardés en mémoire en
  feraient 802 (essayé, 0.14.1). La mémoire résidente du processus ne le
  prouve pas : elle mêle les essais voisins.
- **Identifiants** : une création vérifie que l'identifiant qu'elle
  attribue est libre dans la table des objets ; un superbloc qui annonce
  un prochain identifiant déjà pris est refusé (`Corrupted`), jamais suivi.
- **Suppression** : ce que la validation devra relire pour libérer l'objet
  (son arbre d'étendues) est lu à l'opération, sous le budget de
  l'appelant ; un arbre abîmé refuse la suppression (`Corrupted`) sans
  toucher au volume ni à ce qu'attendent les autres.
- **Lots** (`apply`) : au plus 64 opérations sur au plus 4 dossiers
  (renommage, remplaçant ou non, suppression, création de dossier,
  troncature) ; un journal d'annulation en mémoire défait tout le lot au
  premier refus. Toute opération isolée passe par le même journal.
- **Domaines** : la table (objet 1) est écrite comme un fichier ; un dossier
  vide change de domaine (`set_domain`), ses enfants en héritent ; un
  fichier déplacé d'un domaine à l'autre y est recompté, un dossier ne
  change pas de domaine par déplacement (`CrossDomain`).
- **Validation** : adresses des données neuves, table des domaines,
  données, nœuds, chemin de la table des objets (copie du chemin, niveau
  ajouté au besoin), carte d'espace par point fixe (allouer ou rendre un
  bloc de la carte change la carte ; la boucle s'arrête quand plus rien ne
  bouge), vidage, superbloc et miroir, vidage. L'allocation prend la
  première plage libre depuis un curseur ; une étendue neuve qu'aucune
  plage ne contient d'un tenant est **coupée** en étendues plus courtes. Si
  cela coûte au fichier un nœud d'arbre de plus, il est porté à son domaine
  à la validation, et refusé (`QuotaExceeded`, sans effet) s'il n'y tient
  pas.
- **Échecs** : `NoSpace` et `QuotaExceeded` à la validation laissent
  l'écrivain utilisable (supprimer, ou `discard`) ; toute autre erreur
  (entrée-sortie, structure abîmée) le met en **lecture seule** et abandonne
  les modifications en attente : la génération précédente reste la dernière.
  Un périphérique qui répond `durable() == false` est monté en lecture
  seule, sauf option explicite `allow_volatile`.
- **Heure de modification** (0.20.0) : l'horloge, telle quelle — 0 quand
  l'heure UTC manque (inconnue), et suivie si elle recule (5.9.1). Avant
  0.20.0 : `max(horloge, précédente + 1 ns)`, une heure inventée.

Limites connues, assumées à ce jalon : modifier un fichier charge toute sa
liste d'étendues et réécrit son arbre d'étendues en entier ; un dossier
modifié relit et réécrit tous ses nœuds internes à chaque validation ; la
granularité des trous est celle du bloc à l'écriture mais une écriture
réécrit les étendues entières qu'elle touche (jusqu'à 64 Kio pour un
octet) ; l'allocateur ne cherche pas la meilleure plage ; la validation
peut encore répondre `NoSpace` quand elle porte plusieurs libérations ou
beaucoup d'objets modifiés à la fois sur un volume réduit à son plancher
(la table des objets se réécrit par chemins) — les modifications restent
en attente, en retirer ou les valider par parts ; une suppression lit
l'arbre d'étendues deux fois, à l'opération puis à la validation.

#### 6.1.1 Gros fichiers (0.20.0)

Un fichier bien plus grand que la mémoire du client s'écrit par morceaux à
un décalage, validés en route : ce que l'écrivain tient après une
validation ne grandit pas avec le fichier (essai `ardoise-core`
`tests/gros.rs` : 16 Mio sous 256 Kio de mémoire en attente). Charger les
étendues d'un fichier lit chaque nœud de son arbre **une fois** (parcours
dans l'ordre, mêmes vérifications que la recherche) ; avant 0.20.0, chaque
étendue relisait la descente entière, et le chargement d'un fichier de
quelques dizaines de Mio dépassait la borne de lecture d'`ardoised`.

**Limite réelle** : le format admet 2³² blocs par fichier (16 Tio). Ce qui
borne en pratique la retouche d'un gros fichier est la liste d'étendues
chargée, 48 octets par étendue (64 Kio de données au plus) contre la
mémoire en attente : avec les 4 Mio d'`ardoised`, un fichier se modifie
jusqu'à environ **5 Gio** (87 000 étendues pleines ; moins si ses
étendues sont courtes, un fichier écrit en désordre) ; avec les 64 Mio par
défaut de l'outil `ardoise`, environ 85 Gio. Au-delà, l'écriture est
refusée `PendingLimit`, sans effet ; lire, copier vers un autre fichier
et supprimer restent possibles. Mesuré sur l'hôte (outil `ardoise`) :
4 Gio écrits par `put` en 39 s (130 validations), volume sain à `check`
(7 s), relus à l'octet par `cat` (31 s).

**Écrire sans trace à moitié** : écriture sous le nom d'à côté
`<nom>.~sfs` (tu dans les listages), puis renommage remplaçant, atomique
dans une validation (`Client::stage`, `Client::install`,
`Client::abandon`) — plutôt qu'une transaction : le mécanisme existait
déjà (`Client::replace`), un renommage est une seule validation quelle que
soit la taille, et le fichier provisoire peut être validé par parts sans
rien exposer. Après une coupure, le nom final est l'ancien contenu entier
ou le nouveau entier (essai `ardoise-sim` `tests/gros.rs`, par le vrai
client et le vrai service, toutes les coupures). Le nom d'à côté laissé
par un client mort est retiré au listage suivant de son dossier quand
plus personne ne le tient ; son espace et son quota restent pris
jusque-là.

**Copie côté service** (opération 23) : par pas de 4 Kio lus puis écrits
dans le service, au plus 1 Mio par appel ; deux messages pour 1 Mio au
lieu de 8 192 (4 096 lectures et 4 096 écritures de 256 octets). Pas de
partage d'étendues (reflink) : le format n'a pas de compte de références
(règle 1 de 5.15, chaque bloc atteint au plus une fois). L'avancement est
le décalage que tient le client entre deux appels ; annuler, c'est cesser
d'appeler (puis `abandon`).

### 6.2 Vérification de surface (`scrub`)

`scrub_step` relit la génération validée par pas d'au plus 1 024 blocs
(curseur repris d'un appel à l'autre) : copies du superbloc, carte
d'espace, puis chaque objet avec ses arbres et ses étendues. Il rapporte
les erreurs (64 au plus par pas) sans rien corriger, sauf une copie du
superbloc de la génération courante, réécrite depuis la copie saine. Il n'y
a pas de redondance des données à ce jalon : une étendue abîmée est
signalée, pas réparée.

### 6.3 Du disque au volume (`ardoise-disk`)

Un pilote de blocs sert un disque entier, par secteurs. Entre lui et un
système de fichiers, `ardoise-disk` tient deux règles par ses types, pour
qu'aucun service ne puisse les oublier :

- **ext4 ne s'écrit pas.** `Area`, la zone lue par blocs de 4 096 octets,
  ne demande au disque que le trait `Sectors`, qui ne sait que lire.
  `ext4d` écrit sur ce seul trait n'a aucun chemin d'écriture, même si le
  pilote lui en laissait le droit ; ce droit, il ne le reçoit pas non
  plus (point d'appel du relais en lecture seule du protocole de blocs).
  Deux barrières, dont une ne dépend pas de l'assemblage.
- **Ardoise n'écrit que chez elle.** Le seul périphérique inscriptible,
  `ArdoisePartition`, n'a pas de constructeur public : il sort de
  `ardoise_partition`, qui exige un pilote ouvert en écriture, une
  partition du type `ARDOISE_VOLUME`
  (`AD324926-5D8C-402A-98C8-372AA0E8EE4B`) seule à convenir (ou seule de
  son étiquette), et un volume Ardoise valide déjà dedans (superbloc lu
  et vérifié, taille annoncée dans la partition). Une écriture hors de
  ses blocs entiers est refusée avant le disque. Ce chemin ne formate
  pas : une partition vide, ou qui porte autre chose, n'y est jamais
  écrite.
- **On ne formate que le vierge** (0.13.1 sur l'hôte, 0.15.0 sous QEMU). Quand le
  relais du pilote ne confie qu'**une** partition, en blocs relatifs
  (c'est lui qui en a vérifié le type, et qui borne), `granted` en fait
  le même `ArdoisePartition`, et `claim` décide avant la première
  écriture : un volume Ardoise qui se monte est monté ; une partition
  vierge est formatée ; tout le reste est refusé. `examine`, qui regarde,
  n'a que le trait de lecture. Vierge veut dire **sans signature
  reconnue**, pas nulle — une partition neuve garde les octets de sa vie
  d'avant : ni la marque d'Ardoise à l'une des quatre places de ses
  superblocs, ni l'une des signatures d'une liste finie (`FOREIGN` :
  ext2/3/4, GPT, secteur d'amorçage, LUKS, LVM, XFS, Btrfs, F2FS, swap,
  NTFS, exFAT, ISO 9660, SquashFS, EROFS, bcachefs), lues dans les blocs
  0, 1, 8 et 16, ni enfin (0.22.0, constat A8 de l'audit du 2026-12-24)
  la marque d'Ardoise en tête d'un secteur de 512 octets où que ce soit
  dans la partition. L'ordre compte : le montage, les quatre places, les
  signatures des autres, et seulement alors le balayage — une partition
  étrangère est refusée en quelques lectures à chaque démarrage, et la
  partition n'est lue en entier qu'au moment d'être formatée. Le
  balayage protège un volume plus petit que sa partition (agrandie après
  coup) ou décalé, dont les premiers blocs sont perdus : ses miroirs ne
  sont pas aux places regardées. La marque d'Ardoise sans volume qui se
  monte est un refus : un volume abîmé n'est jamais reformaté. Un bloc
  illisible est un refus, pas un bloc vide. Deux exceptions, pour qu'une
  coupure de courant ne condamne pas la partition. La marque au seul
  bloc 1, à la génération de construction, somme fausse, sans miroir —
  ce que laisse un premier superbloc à demi écrit, quand rien n'a encore
  été validé — fait reprendre le formatage. Et la **marque d'effacement
  en cours** au bloc 0 (`ARDOISE\x01`, 0.22.0), que l'activation du
  chiffrement pose avant d'effacer et que la construction ôte en
  dernier, fait reformater quoi que porte le reste : l'effacement était
  voulu, et commencé. La construction écrit le superbloc primaire puis
  son miroir : coupée après le premier, le volume se monte.
  Enfin, un disque qui ne promet pas de garder ses écritures n'est pas
  formaté, sauf décision explicite (`allow_volatile`, Q10) ; un volume
  déjà là s'y monte en lecture seule. Ces quatre choix — vierge sans être
  nulle, jamais de reformatage d'un volume abîmé, les seules exceptions du
  premier superbloc coupé et de l'effacement commencé, pas de formatage
  sans durabilité — penchent
  tous vers le refus : c'est le disque de l'utilisateur. Une partition
  refusée à tort se rend vierge depuis un autre système, en l'effaçant
  **en entier** (ses signatures seules ne suffisent plus : une marque
  d'Ardoise restée au milieu la fait refuser).

Dans le doute, refus : deux partitions qui conviennent (`Ambiguous`,
jamais « la première »), table abîmée, secteurs ni de 512 ni de 4 096
octets (le lecteur GPT ne les connaît pas), géométrie impossible.

Depuis la 0.14.0, la table est lue par `gres-gpt`, la brique commune de
Silex (dépôt Grès, tag `v0.4.1` alors ; depuis 0.21.2, Grès épinglé par SHA
dans `dependances.toml` : 0.5.0, puis 0.7.0 en 0.22.0), à la place d'`ardoise-gpt` : deux
lectures (l'en-tête, puis les entrées entières) dans un tampon de 64 Kio
pris le temps de la lecture, table vérifiée en entier avant d'en rien
rendre. Ses règles sont plus strictes que celles d'`ardoise-gpt` :
révision 1.0 exigée, entrées de 128, 256 ou 512 octets seulement, chaque
partition dans la zone utilisable de l'en-tête, deux partitions qui se
chevauchent font refuser toute la table ; et plus larges : secteurs de
4 096 octets. `ardoise-disk` ne garde que l'adaptateur (`Sectors` vu comme
`SectorRead`) et le choix par type et étiquette.

Le trait `Sectors` est taillé sur le protocole de blocs de Quartz
(`quartz_wire::block` : secteurs de 512 à 4 096 octets, lecture par plages
de secteurs dans une mémoire que le client confie une fois, la
« fenêtre »). Depuis la 0.13.0, `ardoise-blocs` (dans `services/`, parce
qu'il dépend de Quartz) le réalise sur ce protocole par un seul type,
`ReadDisk`, qui n'émet que quatre demandes : décrire, confier la fenêtre,
lire, reprendre la fenêtre. Écrire et vider n'y sont pas écrits. Un service
de blocs relancé a oublié la fenêtre et le dit : elle lui est confiée de
nouveau et la lecture rejouée, une fois ; tout autre refus est une erreur
d'entrée-sortie.

`ext4d` s'en sert sur Basalte : il reçoit du manifeste son point de
réception et le droit d'appeler le relais de lecture seule de Quartz
(`endpoint:disk`), lui confie 64 Kio, cherche la partition Linux dans la
table GPT, la monte, la sert. Avant de finir sur un refus, il reprend sa
fenêtre, pour que le relais libère la place qu'elle tient (il en a quatre
et n'apprend pas la mort d'un client). Ce n'est plus ce qui fait voir sa
fin : jusqu'à Basalte 0.10.1, tant que le relais tenait la mémoire d'un
processus fini, `init` n'apprenait pas sa fin ; depuis Basalte 0.11.0 il
l'apprend, et une fin non choisie (panique) suffit à faire relancer
`ext4d`, dont la nouvelle vie reprend la place de son point d'appel
(scénario `disque-panique`, rouge sous l'ancien Basalte).

**Le volume Ardoise sur disque (0.15.0, sous QEMU).** Quartz 0.20.0 a un
relais d'écriture, `quartz-partd`, séparé du pilote, qui lit lui-même la
table GPT et n'accorde que la partition d'essai de Silex (`silex-essai` :
type `8E0FB31F-03CD-42C8-B7E6-420B8F9DD880` **et** identifiant unique
`270F876C-8DDC-4754-B653-9728C30EC9F6`, présente une fois exactement). Le
disque qu'il décrit **est** la partition : bloc 0 du client au début de
la partition, tout ce qui en sort refusé par lui, deux fois. `ardoised`,
construit avec `partition`, ne reçoit que ce point d'appel
(`endpoint:partition`) ; le pilote, il ne peut pas l'appeler. Trois
barrières, donc, dont aucune n'est le code d'Ardoise : le relais, le
manifeste, et le pilote qui n'écrit que pour ses relais.

L'écriture passe par un second type d'`ardoise-blocs`, `WriteDisk`, que
seul `ardoised` prend (`ext4d` garde `ReadDisk`, qui ne sait que lire) :
les octets sont déposés dans la fenêtre, puis « écrire » demandé, par
morceaux de ce qu'elle loge ; « vider » est transmis. Il ne dit le disque
inscriptible, et durable, que si le relais s'est décrit inscriptible
(pilote construit avec `ecriture`) : le relais transmet le vidage à la
commande NVMe `Flush`, que le cache d'un vrai disque l'honore n'est pas
prouvé. Une écriture qui sortirait du disque est refusée avant tout
message ; un relais relancé reçoit de nouveau la fenêtre et l'écriture
est rejouée, une fois, avec les mêmes octets.

Au démarrage, `granted` fait de ce disque l'`ArdoisePartition` en entier,
et `claim` décide (ci-dessus) : monté, formaté, ou refusé. Avant tout
refus, la fenêtre est reprise au relais ; les refus définitifs (partition
non accordée, signature étrangère, volume Ardoise abîmé, partition en
lecture seule) finissent le service sans relance. Le volume a un tas de
20 Mio et 4 Mio de modifications en attente au plus ; chaque validation
du client écrit la génération et vide le disque avant de répondre.

## 7. Lecture : invariants vérifiés et travail borné

- Chaque opération reçoit un **budget** de blocs lus (`Budget`) ; chaque
  lecture de bloc le débite avant d'avoir lieu ; épuisé → `WorkLimit`.
- La descente d'un radix ou d'un arbre B+ s'arrête au niveau 0 : le
  niveau décroît strictement, la descente fait au plus 6 ou 8 pas.
- Une étendue est lue entière et vérifiée avant que le moindre octet
  n'atteigne l'appelant.
- Une liste de dossier est paginée (curseur = dernier nom rendu,
  nombre d'entrées demandé borné) : le serveur n'a pas d'état.
- La résolution d'un chemin prend une suite de noms et refuse `.`, `..`
  et tout nom invalide ; sa longueur bornée borne la résolution.
- Une erreur de vérification désigne le bloc et l'objet (`Corrupted`) :
  le reste du volume reste lisible.
- `check` travaille **en flux** : il marque chaque bloc atteint dans une
  carte de bits (un bit par bloc, par fenêtres de 32 512 blocs créées au
  premier bloc atteint qu'elles couvrent), **avant** de le lire ; un bloc
  atteint deux fois est refusé sans être relu. Il lit au plus 2 N + 4 096
  blocs, quoi que l'image annonce. Sa mémoire est débitée d'un compteur
  avant chaque allocation (`CheckLimits::max_memory`, `MemoryLimit`) et
  annoncée par `memory_bound` : 4 128 octets par fenêtre (au plus N / 8
  octets en tout), 48 par objet, 80 par dossier, 32 par domaine — chaque
  objet, dossier ou domaine compté correspond à un bloc réellement lu.

## 8. Décisions sur les questions de l'étape 3

| Question | Décision | Coût |
|---|---|---|
| **Q-A1** sommes des données | **oui**, une somme par étendue de ≤ 16 blocs | 0,05 % d'espace ; lire 64 Kio au plus pour vérifier une lecture de 4 Kio ; sans elles, une corruption silencieuse passerait, et les ajouter changerait le format |
| **Q-A2** réserve | **oui**, `min(max(2 %, 16 Mio), 1 Gio, N/8)`, réglable par l'outil à la création | 2 % d'espace ; la réserve seule ne suffit pas (le domaine système y puise) : le plancher des libérations (5.11) garantit qu'un volume plein se vide |
| **Q-A3** métadonnées en double | **non en v2** ; quatre superblocs ; champ « copies » réservé | une métadonnée corrompue rend un sous-arbre illisible (`Corrupted` localisé) au lieu d'être réparée |
| **Q-A4** instantanés | **après l'étape 3** ; format prêt (objet 3, naissance dans chaque pointeur et étendue) | nul en format |
| **Q3** chemin des données de `fs` | hors d'Ardoise : le cœur lit dans un tampon de l'appelant (`&mut [u8]`), le service copie dans la `Memory` du client par l'appel que Basalte fournira (`memory_write`) ou par le repli mesuré | aucun dans le cœur ; exigence envers Basalte (K1) |
| **Q4** lot atomique | **`apply`** : ≤ 64 opérations de noms (`rename` remplaçant, `remove`, `create_dir`, `truncate`) sur ≤ 4 dossiers, dans une même génération ; contenus écrits avant | Géode écrit puis publie (son patron, D8) |
| **Q10** disque sans vidage durable | **lecture seule** ; écriture permise seulement sur option explicite de l'administrateur (`allow_volatile`), avec un avertissement à chaque montage | un disque sans `FLUSH` est inutilisable en écriture par défaut ; QEMU l'annonce |

## 9. Sources

- OpenZFS, « Checksums and Their Use in ZFS ».
- Wikipédia (anglais), articles « ZFS », « Btrfs », « XFS », « Ext4 »,
  « Apple File System » (consultés le 2026-12-11).
- Documentation du noyau Linux : « ext4 High Level Design », « F2FS »,
  « fs-verity ».
- bcachefs : documentation du projet, « Transactions ».
- Fuchsia : « Filesystem Architecture », « Dot Dot Considered Harmful ».
- Redox : « Schemes ».
- T. S. Pillai et al., « All File Systems Are Not Created Equal », OSDI 2014.
- A. Rebello et al., « Can Applications Recover from fsync Failures? »,
  USENIX ATC 2020.
- J. Corbet, « PostgreSQL's fsync() surprise », LWN, 2018.
- J. Satran et al., RFC 3720 (iSCSI), annexe B.4 : valeurs de CRC32C.
- Non sourcé ici, à relire avant la version 1.0 du format : O. Rodeh,
  « B-trees, Shadowing, and Clones » (ACM TOS, 2008) ; débit de CRC32C par
  l'instruction `crc32` de SSE 4.2 ; historique des ENOSPC de btrfs ;
  métadonnées en clair de fscrypt.
