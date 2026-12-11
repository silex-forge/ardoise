# Ardoise — conception

Ardoise est le système de fichiers de Silex. L'ardoise est la pierre sur
laquelle on écrit, et elle se délite en feuillets : les instantanés que
son format prépare. Ce document est la référence de conception ; il fait
foi pour le format v1 (section 5), que le code de `ardoise-format`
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
mesures ; développement seulement), puis `ardoise-sim` (disque simulé à
coupures, A.2), `silex-proto-fs` et `fs` (service, sur `silex-rt`). Seules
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
| Profondeur absurde | radix ≤ 6 niveaux, arbres B+ ≤ 8 niveaux, vérifiés sur le pointeur racine |
| Longueurs annoncées géantes | aucune allocation proportionnelle à une valeur lue sans borne préalable ; tailles plafonnées (fichier 2³² blocs, dossier 65 536 entrées, nom 255 octets) |
| Travail sans borne | chaque opération porte un **budget de blocs lus** ; épuisé → `WorkLimit` ; prouvé par un périphérique qui compte |
| Étendue hors volume, sur un superbloc, qui en chevauche une autre | refusée (`Corrupted`) avant toute lecture |
| Dossier qui se contient (cycle d'objets) | la résolution de chemin est bornée par le chemin donné ; `check` tient l'ensemble des objets vus et refuse un objet atteint deux fois ou dont le parent ne correspond pas |
| Écriture déchirée, mal dirigée, fantôme | somme rangée dans le **pointeur parent** (et non dans le bloc), génération de naissance dans le pointeur **et** dans l'en-tête du bloc |
| Coupure de courant | copie sur écriture, ordre écrire → vider → superbloc → vider (section 6) ; preuve par exploration des coupures (jalon A.2) |
| Disque qui ment sur la durabilité | `NotDurable` ou premier échec d'écriture ou de vidage → **lecture seule** (Q10) |
| Traversée par `..` | le serveur n'a pas de chemin : un nom refuse `.`, `..`, `/`, NUL ; la résolution du cœur ne connaît pas `..` |
| Rémanence | un bloc n'est publié qu'entièrement écrit ; un trou se lit en zéros sans bloc |
| Objet réemployé | identifiant 40 bits **jamais réemployé** (compteur dans le superbloc) |
| Épuisement du disque | domaines de quota par application, réserve de 2 % pour le système et les validations |

## 3. Idées reprises de l'existant

Colonnes : **verdict** (adoptée, adaptée, écartée), **raison** (par
priorité), **coût**, **piège connu**. Sources en section 9 ; « non
sourcé » marque ce qui n'a pas été relu pour ce document.

| Idée | Chez | Verdict | Raison | Coût | Piège connu à éviter |
|---|---|---|---|---|---|
| Copie sur écriture de tout l'arbre, racine changée par le superbloc | ZFS, btrfs, APFS, bcachefs | **adoptée** | sécurité des données : état toujours cohérent, pas de `fsck` ni de journal à rejouer ; qualité : un seul chemin d'écriture | écritures amplifiées (chemin jusqu'à la racine), amorties par lots | fragmentation des fichiers réécrits au milieu : allocation retardée, étendues plafonnées |
| Journal des métadonnées | ext4 (JBD2), XFS | **écartée** | la copie sur écriture donne l'atomicité ; journal + COW = deux mécanismes à prouver | — | — |
| Journal court pour `fsync` (« log tree ») | btrfs | **écartée en v1, piste notée** | légèreté ; `sync` global suffit tant qu'aucune base de données ne mesure de `sync` trop lents | un `sync` valide toute la génération | une charge à `fsync` fréquents réécrit les chemins de l'arbre à chaque fois |
| Superblocs multiples | ext4, btrfs, F2FS, ZFS (étiquettes) | **adaptée** | stabilité : deux superblocs alternés en tête **et** leurs miroirs aux deux derniers blocs, écrits dans le même lot | un bloc de plus par validation | un miroir jamais relu ne sert à rien : le montage lit les quatre, `check` et `scrub` comparent |
| Somme dans le **pointeur parent** (arbre auto-validant) | ZFS, btrfs | **adoptée** | sécurité : détecte écritures fantômes, mal dirigées, déchirées | — | une somme dans le bloc lui-même ne détecte pas un bloc valide écrit au mauvais endroit |
| **Sommes des données** | ZFS, btrfs, bcachefs | **adoptée** (Q-A1) | sécurité : une corruption silencieuse rend `Corrupted` au lieu de données fausses | 8 octets par étendue ; lecture d'une étendue entière pour en vérifier une partie, d'où **étendues ≤ 16 blocs (64 Kio)** | sans redondance, une somme fausse ne se répare pas : c'est le but |
| Algorithme de somme nommé dans le superbloc | btrfs (`csum_type`), ZFS | **adoptée** | stabilité : passer à une somme cryptographique sans nouveau format | 1 octet ; champ de somme de 64 bits dont 32 servent en v1 | — |
| Génération de naissance dans chaque pointeur | ZFS (« birth txg ») | **adoptée** | rend possibles sans changer le format : instantanés, envoi incrémental, `scrub` incrémental ; renforce la détection des écritures perdues | pointeur de 32 octets au lieu de 16 | — |
| Étendues au lieu de blocs indirects | ext4, XFS, btrfs, APFS | **adoptée** | performance, légèreté | — | — |
| Allocation retardée | ext4, XFS | **adoptée** (A.2) | performance : un fichier écrit en plusieurs fois reçoit des blocs contigus | données en mémoire jusqu'au lot | ext4 a perdu des contenus sur « tronquer puis réécrire » sans `fsync` : chez Ardoise, données et métadonnées d'un lot sont validées ensemble, « écrire un temporaire puis renommer » est toujours sûr |
| Données en ligne dans le nœud | ext4 (`inline_data`), btrfs | **adoptée** | légèreté, performance : un petit fichier coûte un bloc | — | — |
| Répertoires indexés | ext4 (htree), XFS, F2FS, btrfs | **adoptée** : arbre B+ COW | performance : une insertion coûte O(log n) blocs au lieu de réécrire la suite triée | un arbre B+ à écrire et prouver (le même code de descente sert aux étendues) | ordre de clés trompeur dans une image fabriquée : vérifié à chaque nœud |
| Arbres B+ COW génériques | btrfs, bcachefs | **adaptée** | qualité : un arbre B+ pour les dossiers et les longues listes d'étendues ; la table des objets reste un **radix** (identifiants croissants jamais réemployés : dense, sans rééquilibrage) | — | **ENOSPC des arbres** : une suppression COW a besoin de blocs neufs → réserve |
| Réserve d'espace | btrfs (réserve globale), ext4 (blocs réservés) | **adoptée** (Q-A2) | stabilité : une suppression passe **toujours** | 2 % du volume (bornes en 5.11) | sans réserve, un volume plein ne peut plus rien supprimer |
| Instantanés | ZFS, btrfs, APFS, bcachefs | **adaptée : prête dans le format, livrée après l'étape 3** (Q-A4) | la naissance dans chaque pointeur les rend peu coûteux ; YAGNI tant qu'aucun client ne les demande | rien en v1 (objet 3 réservé) | compter l'espace partagé : un bloc est compté au domaine qui l'a fait naître |
| Clones inscriptibles, `reflink` | ZFS, btrfs, XFS, APFS | **écartée en v1** | légèreté : exige des comptes de références par bloc ; Géode déduplique par empreinte | — | comptes de références désynchronisés après coupure |
| Sous-volumes | btrfs, ZFS | **écartée** | les domaines de quota donnent la frontière de compte | — | — |
| Quotas par projet | XFS, ext4, btrfs (qgroups) | **adoptée sous forme de domaines** | sécurité : quotas par application ; compte exact au bloc, à la naissance | table des domaines (objet 1) | qgroups de btrfs, recompte global coûteux : ici jamais de recompte ; `rename` d'un dossier entre domaines refusé, d'un fichier recompté en O(1) par son compte de blocs |
| Compression transparente | ZFS, btrfs, bcachefs, APFS | **écartée en v1** (drapeau réservé dans l'étendue) | sécurité : un décompresseur est un analyseur d'entrée hostile de plus ; légèreté | — | — |
| Chiffrement | APFS, ext4/F2FS (fscrypt), ZFS, bcachefs | **écartée en v1, format prêt** : clé `u32` réservée par domaine | sécurité future : un chiffrement **par domaine** prolonge les bacs à sable ; exige une primitive auditée | — | chiffrer les données sans authentifier les métadonnées (non sourcé) |
| Déduplication en ligne | ZFS (DDT) | **écartée** | légèreté (1 à 5 Go de RAM par To) | — | effondrement sans mémoire |
| Envoi incrémental | ZFS, btrfs | **rendue possible, non livrée** | la naissance suffit | — | — |
| Vérification en ligne (`scrub`) | ZFS, btrfs, bcachefs, XFS | **adoptée** (A.2) | stabilité : trouver une corruption avant un lecteur | lecture de tout le volume, par pas bornés | — |
| Réparation automatique | ZFS, XFS, bcachefs | **adaptée** : superblocs seulement (miroirs) | sans redondance des données il n'y a rien à réparer ; une réparation qui devine détruit des données | — | — |
| Métadonnées en double | btrfs (DUP), ZFS (blocs *ditto*) | **écartée en v1** (Q-A3), champ prévu | sur un seul disque, le double protège des secteurs défaillants, pas d'une image fabriquée | — | — |
| RAID intégré | btrfs, ZFS, bcachefs | **écartée** | un seul disque | — | trou d'écriture du RAID 5/6 de btrfs |
| Groupes d'allocation | XFS, ext4 | **écartée** | l'allocation se fait au lot, par un seul fil de validation | — | — |
| Structure journalisée, nettoyeur | F2FS, LFS | **écartée** | un nettoyeur est une seconde source de complexité | — | — |
| TRIM / `discard` | ext4, btrfs, F2FS | **adaptée** (après A.2) : par lots, après la validation qui libère | performance sur SSD, image creuse | — | un `discard` avant que la génération libératrice soit durable perd des données |
| Barrières (`flush`, FUA) | tous | **adoptée** | sécurité des données | deux vidages par lot | un `flush` qui échoue ne doit **jamais** laisser croire les données écrites (PostgreSQL, LWN 2018 ; Rebello et al., ATC 2020) → lecture seule au premier échec |
| Défragmentation, redimensionnement | ext4, btrfs, XFS | **écartées en v1** ; agrandir sera simple (carte d'espace en radix) | YAGNI | — | la défragmentation casse le partage des instantanés |
| Attributs étendus, ACL, liens, permissions Unix | ext4, XFS, btrfs | **écartées** | l'autorité, ce sont les capacités ; les liens rouvrent la traversée de chemin | — | — |
| Intégrité authentifiée par fichier (Merkle) | fs-verity, Fuchsia blobfs | **écartée dans Ardoise** : Géode vérifie l'authenticité des paquets | une seule vérification d'authenticité dans le système | — | — |
| Service en espace utilisateur, client qui marche les chemins | Fuchsia, Redox, Plan 9 | **adoptée** | sécurité : une poignée de dossier confine par construction | — | `..` jamais côté serveur |
| Surveillance des changements | inotify | **écartée à l'étape 3** | état par client dans un service sans état | — | — |

## 4. Écarts à la conception de l'étape 3 et au brouillon d'Ardoise

| Écart | Avant | Ardoise v1 | Raison, coût |
|---|---|---|---|
| Signature | `SILEXFS\0` | `ARDOISE\0` | le projet porte son nom |
| Sommes | métadonnées seules | métadonnées **et données** | Q-A1 ; 8 octets par étendue |
| Pointeur | 16 octets | 32 octets (naissance, somme 64 bits, niveau) | instantanés futurs, profondeur vérifiable |
| Superblocs | 2 | 4 (deux alternés, deux miroirs) | stabilité ; un bloc écrit de plus par lot |
| Radix | 5 niveaux de 256 | jusqu'à 6 niveaux de 128, hauteur variable | pointeurs de 32 octets ; un petit volume n'a qu'un niveau |
| Blocs de radix et de carte | « en-tête dans chaque bloc de métadonnées » | **sans en-tête** (128 pointeurs pleins, 32 768 bits pleins) | un en-tête coûterait une entrée par bloc et un découpage non binaire ; le pointeur parent porte déjà genre, niveau, naissance et somme : un bloc mal dirigé est détecté par la somme |
| Dossiers | suite triée de blocs | arbre B+ COW | performance des insertions |
| Clé des dossiers | brouillon : (FNV-1a 64 du nom, nom) | **le nom seul** (ordre des octets) | le nom complet est de toute façon dans la clé ; le hachage n'apporte rien à un arbre COW et rend la liste désordonnée ; sans hachage, aucune collision fabriquée possible ; coût : comparaisons de noms entiers dans les nœuds internes (≤ 255 octets) |
| Nœud d'objet | — | champ **parent** et **compte de blocs** | parent : refuser un `rename` qui mettrait un dossier dans son propre sous-arbre, et vérifier l'arbre ; compte : recompte O(1) d'un fichier qui change de domaine |
| Domaine | `{limite, usage}` | `{limite, usage, identité, genre, clé}` | genres (`config`, `cache`, `data`, `user`, `system`), chiffrement futur |
| Versions | brouillon : 0.1.0 = format et outil | 0.1.0 = projet et conception ; jalon A.N → 0.(N+1).0 | un commit par version ; la conception est un livrable à part |

## 5. Format v1, à l'octet

### 5.1 Conventions

- Tous les entiers sont **petit-boutistes**, non signés.
- Un bloc fait **4 096 octets** ; le bloc `n` commence à l'octet `4096 × n`
  du volume (une partition).
- Tout champ « réservé » vaut zéro ; un lecteur v1 **refuse** un réservé non
  nul (un écrivain futur qui s'en sert change de version).
- CRC32C : polynôme de Castagnoli réfléchi `0x82F63B78`, valeur initiale
  `0xFFFFFFFF`, inversion finale (RFC 3720, annexe B.4). Une **somme** est
  un champ de 64 bits : CRC32C dans les 32 bits bas, 32 bits hauts nuls en
  v1 (algorithme 1).
- Les heures sont des nanosecondes UTC depuis 1970-01-01 (`u64`).
- Un identifiant d'objet est un entier de 40 bits : 1 ≤ id < 2⁴⁰.

### 5.2 Disposition

| Bloc | Contenu |
|---|---|
| 0 | superbloc, case 0, primaire |
| 1 | superbloc, case 1, primaire |
| N − 2 | superbloc, case 0, miroir |
| N − 1 | superbloc, case 1, miroir |
| autres | blocs de métadonnées et de données, désignés depuis le superbloc |

`N` est le nombre de blocs du volume (champ `total_blocks`), qui égale la
taille de la partition. 64 ≤ N ≤ 2⁴⁰.

Une génération paire s'écrit dans la case 0 (blocs 0 et N − 2), une
impaire dans la case 1 (blocs 1 et N − 1).

### 5.3 Genres de blocs

| Code | Genre | En-tête | Désigné par |
|---|---|---|---|
| 1 | superbloc | propre (5.4) | position fixe |
| 2 | table des objets (radix) | aucun | pointeur |
| 3 | nœud d'objet | 32 octets (5.6) | pointeur (feuille du radix) |
| 4 | nœud d'arbre d'étendues | 32 octets | pointeur |
| 5 | nœud d'arbre de dossier | 32 octets | pointeur |
| 6 | carte d'espace (radix) | aucun | pointeur |
| 7 | bloc de bits de la carte | aucun | pointeur (feuille du radix) |
| 8 | données | aucun | étendue (5.8) |

### 5.4 Superbloc (4 096 octets)

| Octets | Champ | Règle |
|---|---|---|
| 0..8 | signature | `41 52 44 4F 49 53 45 00` (`ARDOISE\0`) |
| 8..10 | version | 1 |
| 10 | algorithme de somme | 1 = CRC32C |
| 11 | case | 0 ou 1 ; égale `génération mod 2` et la position lue |
| 12 | copie | 0 primaire, 1 miroir ; égale la position lue |
| 13 | copies des métadonnées | 1 (Q-A3 ; 2 réservé) |
| 14..16 | réservé | 0 |
| 16..20 | taille de bloc | 4 096 |
| 20..24 | fonctions incompatibles | 0 (tout bit inconnu est refusé) |
| 24..32 | `total_blocks` | 64 ≤ N ≤ 2⁴⁰, égal à la taille de la partition |
| 32..40 | génération | ≥ 1 |
| 40..56 | UUID du volume | quelconque |
| 56..88 | pointeur de la table des objets | genre 2 (5.5) |
| 88..120 | pointeur de la carte d'espace | genre 6 |
| 120..128 | prochain identifiant d'objet | 16 ≤ x ≤ 2⁴⁰ |
| 128..136 | heure de la validation | ns UTC |
| 136..144 | blocs réservés | ≤ N / 2 (5.11) |
| 144..152 | blocs utilisés | ≤ N ; égal au nombre de bits à 1 de la carte |
| 152..4088 | réservé | 0 |
| 4088..4096 | somme | CRC32C des octets 0..4088 |

Montage : les quatre copies sont lues ; une copie est **valide** si sa
somme est juste, et si signature, version, algorithme, taille de bloc,
fonctions, copies des métadonnées, réservés, case, copie et
`total_blocks` respectent le tableau. Le montage retient la génération la
plus haute parmi les copies valides ; à génération égale, le primaire.
Aucune copie valide : `NoValidSuperblock`. Une copie valide de même
génération et de contenu différent, ou un miroir en retard sur son
primaire, est **signalé** (rapport de montage) ; la réparation se fait au
lot suivant (A.2).

### 5.5 Pointeur (32 octets)

| Octets | Champ | Règle |
|---|---|---|
| 0..8 | bloc | 0 = pointeur nul (alors les 32 octets sont nuls) ; sinon hors des quatre superblocs et < N |
| 8..16 | génération de naissance | 1 ≤ naissance ≤ génération montée |
| 16..24 | somme | CRC32C du bloc désigné (4 096 octets) |
| 24 | genre | genre du bloc désigné (5.3) : 2 à 7 |
| 25 | niveau | 0 pour un nœud d'objet ou un bloc de bits ; sinon niveau du nœud désigné |
| 26..32 | réservé | 0 |

Le lecteur vérifie, avant d'utiliser le contenu d'un bloc : la somme, le
genre attendu à cet endroit, le niveau attendu (exactement celui du parent
moins un), et pour un bloc à en-tête l'accord de l'en-tête avec le pointeur.

### 5.6 En-tête des nœuds (32 octets, genres 3, 4, 5)

| Octets | Champ | Règle |
|---|---|---|
| 0 | genre | égal au genre du pointeur |
| 1 | niveau | égal au niveau du pointeur |
| 2..4 | réservé | 0 |
| 4..8 | nombre d'entrées | selon le genre |
| 8..16 | objet | identifiant de l'objet propriétaire |
| 16..24 | génération d'écriture | égale à la naissance du pointeur |
| 24..32 | réservé | 0 |

### 5.7 Table des objets (radix) et carte d'espace

**Table des objets.** Blocs de genre 2, sans en-tête : 128 pointeurs de 32
octets. La hauteur `h` (1 à 6) vaut `niveau de la racine + 1` ; un
identifiant `id < 128^h` se décompose en chiffres de 7 bits, du plus fort
(choisit l'entrée de la racine) au plus faible (choisit l'entrée du bloc de
niveau 0). Une entrée d'un bloc de niveau `l ≥ 1` désigne un bloc de genre
2 et de niveau `l − 1` ; une entrée d'un bloc de niveau 0 désigne un nœud
d'objet (genre 3, niveau 0) dont l'en-tête porte cet identifiant. Un
sous-arbre absent est un pointeur nul ; un identifiant ≥ `128^h` n'existe
pas. L'entrée 0 du radix est toujours nulle.

**Carte d'espace.** Même radix (genre 6) ; ses feuilles sont des blocs de
bits (genre 7) de 32 768 bits. Le bit `b` (octet `b / 8`, bit `b mod 8`, du
poids faible) de la feuille `f` vaut 1 si le bloc `32768 × f + b` est
alloué. Une feuille absente vaut « tous libres ». Les blocs ≥ N valent 0 ;
les quatre superblocs valent 1. `check` exige que les blocs alloués soient
**exactement** les blocs atteints depuis le superbloc monté (dont les
blocs de la carte elle-même), et que leur nombre égale « blocs utilisés ».

### 5.8 Étendue (32 octets)

| Octets | Champ | Règle |
|---|---|---|
| 0..4 | bloc logique | premier bloc du fichier couvert |
| 4..6 | longueur | 1 à 16 blocs |
| 6..8 | drapeaux | 0 (bit 0 réservé à la compression future) |
| 8..16 | bloc physique | l'étendue entière est dans le volume, hors superblocs |
| 16..24 | naissance | 1 ≤ naissance ≤ génération montée |
| 24..32 | somme | CRC32C des `longueur × 4096` octets |

Les étendues d'un fichier sont triées par bloc logique, sans
chevauchement logique ; aucune ne dépasse `ceil(taille / 4096)` ; une
plage sans étendue est un **trou** et se lit en zéros. Deux étendues ne
partagent aucun bloc physique (vérifié par `check`).

### 5.9 Nœud d'objet (genre 3, un bloc)

En-tête (5.6, nombre d'entrées = nombre d'étendues en mode 1, sinon 0),
puis :

| Octets | Champ | Règle |
|---|---|---|
| 32 | genre d'objet | 1 fichier, 2 dossier, 3 table des domaines |
| 33 | rangement | 0 en ligne, 1 liste d'étendues, 2 arbre d'étendues, 3 arbre de dossier |
| 34..36 | drapeaux | 0 |
| 36..40 | domaine | indice dans la table des domaines |
| 40..48 | taille | octets (fichier, table) ; entrées (dossier) |
| 48..56 | création | ns UTC |
| 56..64 | modification | ns UTC, ≥ création |
| 64..72 | parent | identifiant du dossier parent ; 0 pour la racine et les objets 1 et 3 |
| 72..80 | blocs comptés | blocs dont l'objet est le père : nœud, données, nœuds d'arbre |
| 80..96 | réservé | 0 |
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
dossier prend 3. Taille d'un fichier ≤ 2³² × 4 096 octets (au plus 2³² blocs,
cohérent avec le bloc logique de 32 bits des étendues) ; d'un dossier ≤
65 536.

### 5.10 Arbres B+ (genres 4 et 5)

Un nœud de niveau 0 est une feuille ; un nœud de niveau `l ≥ 1` a des
enfants de niveau `l − 1`. Profondeur ≤ 8 (niveau de la racine ≤ 7). Les
clés d'un nœud sont **strictement croissantes** ; la clé `i` d'un nœud
interne est la plus petite clé du sous-arbre `i`, et tout le sous-arbre
`i` est dans `[clé i, clé i+1)` ; le sous-arbre 0 commence à la borne
reçue du parent. Un nœud a au moins une entrée.

**Arbre d'étendues (genre 4).** Feuille : `nombre` étendues (5.8) à partir
de l'octet 32, au plus 127. Interne : entrées de 40 octets
`{bloc logique u32, réservé u32, pointeur}`, au plus 101.

**Arbre de dossier (genre 5).** Les entrées sont de longueur variable,
serrées à partir de l'octet 32, sans dépasser le bloc ; le reste du bloc
est à zéro. Feuille : `{objet u64, genre u8, longueur du nom u8, nom}`
(10 + longueur octets). Interne : `{longueur du nom u8, nom, pointeur}`
(33 + longueur octets). La clé est le **nom**, ordonné octet par octet. Le
genre d'une entrée (1 fichier, 2 dossier) égale celui du nœud désigné ;
l'objet est ≥ 16. Le nombre total d'entrées d'un dossier égale sa taille.

Noms : 1 à 255 octets, UTF-8 valide, sans `/` ni NUL, différents de `.` et
de `..`. Deux noms sont égaux si leurs octets le sont (aucune
normalisation : deux noms visuellement proches restent distincts, c'est
l'affichage qui échappe).

### 5.11 Objets réservés, domaines, réserve

| Objet | Rôle |
|---|---|
| 1 | table des domaines (genre d'objet 3) : suite d'enregistrements de 32 octets, indice = numéro de domaine |
| 2 | dossier racine (genre 2, parent 0) |
| 3 | table des instantanés : **nul** en v1 (Q-A4) |
| 4 à 15 | réservés, nuls |
| ≥ 16 | objets ordinaires |

Enregistrement de domaine (32 octets) : `limite u64` (blocs ;
`u64::MAX` = sans limite), `usage u64` (blocs comptés), `identité u64`
(attribuée par `permd`, 0 pour le système), `genre u8` (0 système,
1 `config`, 2 `cache`, 3 `data`, 4 `user`), réservé `3 × u8`, `clé u32`
(0 en v1 : chiffrement futur). Le domaine 0 est le système : genre 0,
identité 0, limite `u64::MAX` ; aucun autre domaine n'est de genre 0
(`BadSystemDomain`). `usage ≤ limite` ; la taille de la table est un
multiple de 32, au moins 32 et au plus 1 Mio (32 768 domaines). Tout objet
ordinaire désigne un domaine existant.

Réserve (Q-A2) : `r = min(max(2 % de N, 4 096), 262 144, N / 8)` blocs
(16 Mio ≤ r ≤ 1 Gio sur un volume d'au moins 128 Mio). Seuls le domaine
système et la validation des lots peuvent y puiser ; une suppression ne
peut donc jamais échouer faute de place.

### 5.12 Limites

| Grandeur | Limite | Constante |
|---|---|---|
| Volume | 64 à 2⁴⁰ blocs (4 Pio) | `MIN_VOLUME_BLOCKS`, `MAX_VOLUME_BLOCKS` |
| Objets créés sur la vie du volume | 2⁴⁰ − 16 | `MAX_OBJECT_ID` |
| Fichier | 2³² blocs (16 Tio) | `MAX_FILE_BLOCKS` |
| Étendue | 16 blocs | `MAX_EXTENT_BLOCKS` |
| Données en ligne | 3 072 octets | `MAX_INLINE` |
| Étendues dans le nœud | 96 | `MAX_NODE_EXTENTS` |
| Hauteur du radix | 6 | `MAX_RADIX_HEIGHT` |
| Profondeur d'un arbre B+ | 8 | `MAX_TREE_DEPTH` |
| Nom | 1 à 255 octets | `MAX_NAME_LEN` |
| Entrées d'un dossier | 65 536 | `MAX_DIR_ENTRIES` |
| Domaines | 32 768 (table de 1 Mio) | `MAX_DOMAINS` |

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

Preuve (A.2) : un disque simulé enregistre écritures et vidages ; pour
chaque suite d'opérations tirée, on coupe après **chaque** écriture, en
explorant les sous-ensembles d'écritures non vidées qui ont atteint le
disque (réordonnancement permis entre deux vidages) et les écritures
déchirées à 512 octets ; à chaque remontage, l'état vaut exactement celui
d'une génération validée du modèle.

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

## 8. Décisions sur les questions de l'étape 3

| Question | Décision | Coût |
|---|---|---|
| **Q-A1** sommes des données | **oui**, une somme par étendue de ≤ 16 blocs | 0,05 % d'espace ; lire 64 Kio au plus pour vérifier une lecture de 4 Kio ; sans elles, une corruption silencieuse passerait, et les ajouter changerait le format |
| **Q-A2** réserve | **oui**, `min(max(2 %, 16 Mio), 1 Gio, N/8)`, réglable par l'outil à la création | 2 % d'espace ; trop petite, un volume plein se bloque |
| **Q-A3** métadonnées en double | **non en v1** ; quatre superblocs ; champ « copies » réservé | une métadonnée corrompue rend un sous-arbre illisible (`Corrupted` localisé) au lieu d'être réparée |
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
