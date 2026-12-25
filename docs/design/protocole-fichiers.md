# Protocole de fichiers d'Ardoise (`SFS1`)

Ce que se disent le service de fichiers et ses clients. Réalisé des deux
côtés par la crate `ardoise-proto` (`no_std`, sans `unsafe`, aucune
dépendance) ; servi par `ardoise-serve` au-dessus d'un trait `Volume`, donc
par `ardoised` (volume Ardoise) comme par tout autre système de fichiers
qui réalise ce trait.

## 1. Cadre

- Le service est un processus isolé, ses clients aussi. Un client **appelle**
  (`call` de Basalte sur la poignée `endpoint:<service>` de son manifeste),
  le service **répond aussitôt** : il n'attend jamais un client.
- Un message : l'étiquette `0x5346_5331` (`SFS1`) dans le mot `info`,
  **quatre mots** de 64 bits, et **au plus 256 octets** de données (le
  tampon de messages du fil). Aucune poignée du noyau ne voyage, sauf
  celle que porte la réponse à une dérivation (section 2.1).
- L'identité d'un client est l'étiquette que le noyau joint à son appel
  (posée par `init` sur sa poignée d'appel : son rang dans le manifeste).
  Le client ne peut pas la changer : étiqueter une poignée demande
  `RECEIVE` ou `MANAGE` sur le point de réception (Basalte,
  `handle_duplicate` avec `DUPLICATE_SET_TAG`), que seul le service tient.
  Il peut la donner s'il a reçu `endpoint:<service>+give` : qui la reçoit
  parle en son nom.
- Chaque côté tient l'autre pour hostile. Le service refuse toute demande
  qui n'a pas exactement la forme ci-dessous ; le client vérifie chaque mot
  d'une réponse avant d'en rendre quoi que ce soit.

## 2. Ce qu'un client peut nommer

Le service associe à chaque appelant un **droit** : un dossier du volume et
la permission d'y écrire ou non. Un appelant sans droit est refusé
(`Denied`).

Un **chemin** est relatif à ce dossier : au plus 255 octets, des noms
séparés par un seul `/`, sans `/` en tête ni en queue. Le chemin vide
désigne le dossier lui-même. Un **nom** suit la règle du format : 1 à 255
octets, UTF-8 valide, sans `/` ni NUL, différent de `.` et de `..`.

Aucun chemin ne remonte et le service ne suit ni lien ni point de
montage : un client ne nomme rien hors de son sous-arbre. Un volume
Ardoise n'a pas de lien ; un volume étranger (ext4) en a : le lien y est
une **donnée**, listée avec son genre, dont la cible se lit (demande 12)
sans que le service la suive jamais, et que nul chemin ne traverse
(`NotADirectory`). Le client d'`ardoise-proto`
n'envoie pas un chemin invalide (`Unsendable`) ; envoyé quand même, il est
refusé (`InvalidName`).

### 2.1 Poignées dérivées (0.16.0)

Un client peut **dériver** de son droit une poignée d'accès bornée à l'un
de ses dossiers (demande 13), et la donner : à un enfant qu'il lance (sous
un préfixe de son espace de noms, `basalte_sys::spawn::Loader::spawn_in`),
ou dans un message. C'est une poignée `SEND` du noyau vers le service,
avec `DUPLICATE` et `TRANSFER`, étiquetée par le service : le noyau joint
cette étiquette à chaque appel, et le service y lit le droit dérivé, comme
celui d'un appelant d'`init`. Qui la tient voit le dossier dérivé comme
son sous-arbre, avec les règles de la section 2 : aucun chemin ne remonte
au-dessus, ni `..`, ni chemin absolu, ni lien, ni renommage.

- **Jamais plus large** : le dossier est pris dans le sous-arbre de qui
  dérive ; l'écriture n'est donnée qu'à qui écrit (sinon `Denied`) ; la
  lecture seule se dérive d'une poignée en écriture, jamais l'inverse. Une
  poignée dérivée dérive à son tour, sous les mêmes règles.
- **Ce qu'elle tient** : un dossier par son identité, pas par son nom ;
  renommé par son parent, elle le suit ; supprimé, elle rend `NotFound`.
  Ses poignées d'objets ouverts sont à elle seule, comme celles de tout
  client.
- **Y renoncer** (demande 14, par la poignée elle-même) : elle, toutes ses
  copies (chez un enfant aussi) et tout ce qui en a été dérivé cessent de
  servir ; le service fait révoquer leurs étiquettes par le noyau
  (`endpoint_revoke`), un appel suivant échoue au transport. Un appelant
  d'`init` n'a rien à quoi renoncer (`Denied`).
- **Bornes** : 16 poignées dérivées vivantes par origine (un appelant
  d'`init` et tout ce qui descend de lui), et **chaque appelant nommé a sa
  réserve** (0.22.0, constat A9 de l'audit du 2026-12-24 ; les appelants
  du droit commun en partagent une) : aucun client ne prive les autres,
  quoi qu'il prenne ; au-delà, `Limit`. Jusqu'à la 0.21.8 il y en avait 64
  en tout : quatre applications les prenaient toutes. La poignée du
  dossier privé (demande 15) **redemandée remplace la précédente**, qui
  est révoquée avec ce qui en descend : un client qui la redemande à
  chaque démarrage sans y renoncer n'épuise plus sa réserve — et ne doit
  pas compter sur l'ancienne. Une étiquette n'est jamais redonnée,
  ni par un processus du service ni par le suivant (0.21.7) : les numéros
  partent de l'**époque** du processus, l'horloge monotone du noyau lue à
  son démarrage (nulle ou absente : un mot d'aléa du processeur, non
  nul ; sans l'un ni l'autre, personne ne dérive — 0.21.8,
  `ardoise_serve::derive_epoch`).
- **Durée** : celle du processus du service. Le noyau, lui, **garde** les
  poignées des clients quand `init` relance le service (même point de
  réception, nouveau processus) : avant la 0.21.7, le service relancé
  repartait de l'étiquette 1, et une poignée dérivée avant la relance
  ouvrait le dossier qu'un autre venait de dériver (audit du 2026-12-24,
  constat A2). Désormais le service, avant de servir, fait couper par le
  noyau toutes les poignées dérivées d'avant (`endpoint_revoke` sur tout
  l'espace d'étiquettes du serveur) ; si le noyau le refuse, il ne donne
  aucune poignée dérivée et le dit au journal. Un client en redérive par
  la poignée que lui donne `init`. Le service n'apprend pas la mort d'un
  enfant : son lanceur renonce pour lui.
- Un service qui ne sait pas donner de poignée (`ext4d`) refuse la
  dérivation (`Unsupported`).

Sur Basalte, seul le détenteur de `RECEIVE` avec `DUPLICATE` étiquette
une poignée. Le manifeste le donne à `ardoised` par `receive+tag`
(Basalte 0.14.0) : `RECEIVE`, `SEND`, `DUPLICATE` et `TRANSFER` sur son
propre point de réception, jamais `MANAGE`. Les étiquettes dérivées sont
dans l'espace du serveur (bit 63, `SERVER_TAG`), où `init` n'étiquette
jamais et que le service peut révoquer sans `MANAGE` ; les clients d'`init`
échappent à toute révocation du service (`ardoise_boucle::serve_derivable`).
Sans `+tag`, chaque dérivation est refusée (`Limit`). En 0.16.0, faute de
ce droit, un second fil relayait le point de réception d'`init` vers un
point de réception du service : retiré en 0.16.1.

### 2.2 Dossiers privés (0.17.0)

Le service peut tenir une **table des clients** (`ardoise_serve::
parse_table`, donnée à `ardoised` par l'assemblage à la construction,
variable `ARDOISE_CLIENTS`) : pour chaque rang du manifeste, un **nom** et
un **espace**. Chaque client de la table a son **dossier privé**,
`prive/<nom>` à la racine du volume, fait s'il manque ; nul autre ne
l'atteint :

- `prive` : ce dossier est sa racine, son seul droit (en écriture) ;
  `home` lui est hors d'atteinte. Un client écrit pour `home` n'a rien à
  changer : ses chemins tombent dans son dossier privé.
- `partage` : sa racine est `home`, en écriture, et son dossier privé lui
  vient par une poignée (demande 15), à ouvrir comme une poignée dérivée.
- Un rang absent de la table est refusé (`Denied`) ; sans table, `home` à
  tout appelant, et aucun dossier privé (demande 15 : `Denied`).

Le dossier privé est **nommé** (pas numéroté par le rang) : réordonner le
manifeste et refaire la table ne donne pas les fichiers d'un service à un
autre. Aucun chemin n'y mène depuis `home` ni depuis un autre dossier
privé (`prive` est à côté de `home`, et aucun chemin ne remonte) ; un lien
n'est jamais traversé, même si un volume le résolvait (le service ne
descend que dans un dossier) ; une poignée dérivée ne demande pas de
dossier privé, pas même celui de son origine (`Denied`). Un même dossier
privé n'est jamais donné à deux rangs.

**Reprise** : la table peut nommer des fichiers à sortir de `home` (ce
qu'un service y rangeait avant d'avoir un dossier privé). Au démarrage,
chacun est déplacé dans le dossier privé par un renommage, tout ou rien ;
présent des deux côtés, il est laissé où il est et le service le dit au
journal ; tout est validé avant de servir. Rien n'est jamais écrasé.

Le service le dit au journal, un client par ligne. Une table douteuse (rang
répété, nom invalide, espace inconnu, quota absent ou illisible, plus de
16 clients ou de 4 fichiers) est refusée entière : le service s'arrête
sans rien servir.

Forme d'une entrée : `rang:nom:espace:quota[:fichier,fichier…]`, entrées
séparées par `;`, sans blanc.

Limite : un fichier privé est rangé en clair sur le volume ; le service, et
qui lit le disque, le lisent. Le chiffrement au repos viendra avec
Obsidienne et Onyx.

### 2.2.1 Quotas (0.18.0)

Chaque client de la table a un **quota** : `<taille>/<nombre>`, la taille
en octets (décimale, suivie au plus de `K`, `M` ou `G`, puissances de
1 024 ; au plus 1 Tio), le nombre de fichiers et dossiers (au plus un
million) ; ni l'un ni l'autre nul. Exemple :
`17:bureau:partage:2G/200000;15:reseau:prive:256K/16:.reseau`.

- Le dossier privé d'un client `prive` est **son compte** : tout ce qu'il
  y range s'y compte, au bloc de 4 Kio, métadonnées comprises (nœuds,
  feuilles de dossier, arbres d'étendues), et chaque fichier ou dossier,
  le dossier privé lui-même compris. Sa **place est gardée** : tant que
  le service tourne, rien d'un autre compte ne grandit sans laisser libres,
  en plus de la réserve du volume, deux fois le quota d'octets de chaque
  compte gardé — de quoi y récrire tout ce qu'il tient et grandir jusqu'à
  son quota en une validation. Un client qui remplit le volume ne prive
  donc pas les autres d'enregistrer.
- `home` et les dossiers privés des clients `partage` forment **un compte
  commun**, borné par la somme de leurs quotas, sans place gardée : c'est
  lui qui remplit le volume, s'il en a le quota.
- Au-delà de son quota, une demande est refusée par **`QuotaExceeded`**
  (10), sans effet ; faute de place sur le volume, par `NoSpace` (9). Un
  refus vaut pour une demande : une écriture faite de plusieurs demandes
  (un client écrit au plus 256 octets par demande) s'arrête à la première
  refusée, ce qui précède écrit ; un remplacement (`Client::replace`)
  reste tout ou rien, et tient le temps de l'écrire deux fois la place du
  fichier.
- Le compte est **durable** : il est rangé dans la table des domaines du
  volume, écrite dans la même génération que ce qu'il compte (une coupure
  laisse l'un et l'autre d'avant, ou l'un et l'autre d'après) ;
  `ardoise check` le recompte. Il suit l'arbre, pas les demandes : un
  fichier supprimé, même ouvert, rend sa place aussitôt (la poignée
  n'écrit plus rien : `NotFound`) ; renommer dans son compte ne change
  rien ; tronquer rend les blocs, agrandir par troncature ne coûte rien
  tant que rien n'y est écrit ; un remplacement par renommage décompte la
  cible ; il n'y a pas de lien ; une poignée dérivée écrit dans le compte
  de son origine.
- Au démarrage, `ardoised` range chaque compte avant de servir : un
  volume d'avant (tout dans le compte du système) est **repris**, objet par
  objet, chaque dossier avant ce qu'il contient, des validations au besoin
  entre deux objets ; coupée, la reprise recommence au démarrage suivant
  (les limites du compte restent levées jusqu'à la fin). Un compte qui
  tient déjà plus que son quota (un quota baissé) garde ce qu'il tient,
  rien de plus n'y entre, et le journal le dit.
- Sans table : aucun quota, comme avant.

### 2.2.2 Clés du chiffrement au repos (0.19.0)

- La table des clients peut désigner **un** client des clés : le suffixe
  `+cles` sur son espace (`9:bureau:partage+cles:1G/100000`) ; deux :
  table refusée. Seul ce client envoie les demandes 16 à 21 ; tout autre
  appelant, et toute poignée dérivée (même du client des clés), reçoit
  `Denied`. Ces demandes passent avant tout droit de dossier.
- **Activer** (17) reformate le volume en volume chiffré neuf (tout ce
  qu'il tenait est perdu, chaque bloc remis à zéro), recrée `home`, et
  rend la **clé de secours** (32 octets, à montrer une fois) ; droits,
  dossiers privés, sessions et poignées dérivées sont oubliés, et le
  service refait l'admission avant la demande suivante. Sur un volume déjà
  chiffré : `Exists`, sans rien oublier (pas de réactivation sur place).
  Tout l'aléa est tiré avant le premier effacement : sans lui,
  `NoEntropy` et rien n'a changé. Coupée en route, l'activation n'a pas
  rendu de réponse ; au démarrage suivant, le volume est l'ancien, ou un
  volume neuf en clair, ou le volume neuf chiffré (`KeyState` le dit) :
  elle n'est pas « tout ou rien » comme une validation (note du
  chiffrement, §12).
- **Verrouillé** (au démarrage, ou après la demande 21), un fichier d'un
  dossier privé chiffré se liste, se décrit et se supprime, mais l'ouvrir
  pour écrire, le lire ou le créer rend `Locked`. Déverrouiller (18) prend
  la phrase (mot 1 = 0) ou la clé de secours (mot 1 = 1, 32 octets) ; un
  secret qui n'ouvre rien : `BadSecret`. Sur un volume en clair :
  `Unsupported`.
- Changer la phrase (19) garde la clé de secours ; tourner la clé
  maîtresse (20) réécrit tout le contenu chiffré sous une clé neuve et rend
  une clé de secours neuve (l'ancienne n'ouvre plus rien). Les deux
  valident aussitôt ce qui était en attente, puis eux-mêmes.
- **Ce que répondent 19 et 20** (0.22.0) : une réussite porte, dans son
  mot 2, ce qu'il reste de l'ancien secret — `0` (`Old::Erased`) :
  l'ancienne table des clés est effacée du périphérique, l'ancien secret
  n'ouvre plus rien ; `1` (`Old::Left`) : l'opération est faite et
  tient, mais le périphérique a refusé l'effacement, l'ancien secret
  ouvre peut-être encore un état ancien, et l'effacement sera repris au
  démarrage suivant. Une **issue
  incertaine** — le périphérique n'a pas confirmé, le volume s'ouvrira au
  démarrage suivant avec l'ancien secret **ou** le nouveau — est l'échec
  `Unsettled` (25) pour 19, et pour 20 une réponse au mot 2 à `2`
  (`Old::Unsettled`), qui porte la clé de secours neuve : ce n'est **pas**
  une réussite. Le client doit dire à l'utilisateur de garder les deux
  phrases (et les deux clés de secours) et de refaire l'opération. Tout autre échec : rien
  n'a changé. Le service écrit les trois premiers cas à son journal
  (`key change done, old secret not erased…`, `key change unsettled…`,
  `key change not done…`), et `key change done, but the disk refused a
  write…` quand la réussite est entière mais que le service n'écrit plus
  jusqu'au redémarrage. **Client et service doivent être de la même
  version** : un client d'avant la 0.22.0 exige un mot 2 nul ; sur
  `Old::Left` il rend `Malformed` alors que l'opération est faite, et la
  clé de secours neuve d'une rotation est perdue pour lui.
- Les secrets ne sont jamais journalisés : le client et le service les
  tiennent dans `Hidden`, dont le `Debug` ne montre rien. Depuis 0.21.1,
  la réponse qui porte la clé de secours est `Reply::Secret` (encodée
  comme `Data`, `Debug` muet), et `ardoise_serve::wipe_secrets` efface
  la demande et la réponse d'une demande de clés ; la boucle d'`ardoised`
  l'appelle et remet aussi sa page de messages à zéro. Un client devrait
  faire de même de ses tampons.

### 2.3 Poignées d'objets

Une **poignée** désigne un objet ouvert : un nombre de 32 bits non nul,
choisi par le service, valable pour le seul client qui l'a reçue. Au plus
16 par client. Chaque appelant admis par son nom et chaque poignée dérivée
vivante a sa session à lui (0.21.7 : auparavant huit sessions pour tous,
qu'une seule application pouvait occuper par ses poignées dérivées) ; les
appelants servis par le droit commun d'un volume en clair, sans droit à
leur nom, en partagent 8 (un client qui a tout fermé ne compte plus). Une poignée fermée ne revaut jamais. Elle suit
son objet s'il est renommé ; s'il est supprimé, elle rend `NotFound`. Un
service relancé ne connaît aucune poignée d'avant (`BadHandle`) : le client
rouvre.

## 3. Demandes

Mot 0 : l'opération. Tout mot non cité vaut 0, toute donnée non citée est
absente, sinon `BadRequest`.

| Op | Nom | Mot 1 | Mot 2 | Mot 3 | Données | Réponse |
|---:|---|---|---|---|---|---|
| 1 | ouvrir | drapeaux | | | chemin | poignée, genre, taille |
| 2 | fermer | poignée | | | | fait |
| 3 | lire | poignée | décalage | longueur, 1 à 256 | | octets |
| 4 | écrire | poignée | décalage | | 1 à 256 octets | nombre écrit |
| 5 | tailler | poignée | taille | | | fait |
| 6 | lister | poignée | 1 : daté (0.20.0) | | nom précédent, ou rien | une entrée (datée), ou fin |
| 7 | métadonnées | poignée, ou 0 | 1 : daté (0.20.0) | | chemin si le mot 1 vaut 0 | genre, taille, date (ou dates) |
| 8 | créer un dossier | | | | chemin non vide | fait |
| 9 | renommer | longueur du départ | 1 : remplacer | | départ puis arrivée, accolés | fait |
| 10 | supprimer | | | | chemin non vide | fait |
| 11 | synchroniser | | | | | génération |
| 12 | lire un lien | | | | chemin non vide | octets : la cible |
| 13 | dériver | 1 : écriture | | | chemin d'un dossier, ou rien | dérivé, une poignée du noyau jointe |
| 14 | renoncer | | | | | fait |
| 15 | dossier privé (0.17.0) | 1 : écriture | | | | dérivé, une poignée du noyau jointe |
| 16 | état des clés (0.19.0) | | | | | octets : 0 en clair, 1 verrouillé, 2 déverrouillé |
| 17 | activer le chiffrement | | | | phrase, 1 à 128 octets | octets : la clé de secours (32) |
| 18 | déverrouiller | 1 : clé de secours | | | phrase (1 à 128 octets), ou la clé (32) | fait |
| 19 | changer la phrase | longueur de l'actuelle | | | actuelle puis nouvelle, accolées, chacune non vide | fait ; mot 2 : 0 ancien secret effacé, 1 non effacé (0.22.0) |
| 20 | tourner la clé maîtresse | longueur de la phrase actuelle | | | actuelle puis nouvelle | octets : la clé de secours neuve (32) ; mot 2 : comme 19, et 2 issue incertaine |
| 21 | verrouiller | | | | | fait |
| 22 | espace (0.20.0) | | | | | espace |
| 23 | copier (0.20.0) | poignée source | poignée destination | longueur, 1 à 1 Mio | décalage source, décalage destination (16 octets LE) | copié |
| 24 | supprimer un arbre (0.21.0) | | | | chemin non vide | fait |
| 25 | version d'un dossier (0.21.0) | poignée d'un dossier | | | | version |

Drapeaux d'ouverture : `CREATE` 1, `EXCLUSIVE` 2, `TRUNCATE` 4,
`DIRECTORY` 8, `WRITE` 16. `DIRECTORY` s'emploie seul (ouvrir un dossier
pour le lister) ; `CREATE` et `TRUNCATE` demandent `WRITE` ; `EXCLUSIVE`
demande `CREATE`. Sans `DIRECTORY`, un dossier est refusé (`NotAFile`) ;
avec, un fichier l'est (`NotADirectory`). Une ouverture refusée ne crée ni
ne vide rien.

Lire rend moins d'octets que demandé à la fin du fichier seulement. Écrire
écrit tout ou rien ; `décalage + longueur` tient dans 64 bits (`TooLarge`).

Lister rend l'entrée qui suit le nom donné : le client repasse le dernier
nom reçu. Le parcours n'a donc pas d'état chez le service, survit aux
créations et suppressions faites entre deux appels, et rend chaque entrée
une fois. L'ordre est celui des octets du nom dans un dossier en clair ;
dans un dossier aux **noms chiffrés** (0.21.0), celui de leur hachage à
clé, stable tant que la clé ne tourne pas : **trier pour l'affichage
revient au client**. Le client refuse un nom vide ou égal au nom donné
(avant 0.21.0, il exigeait un nom plus grand). Verrouillé, lister un
dossier aux noms chiffrés, y chercher, y créer, y retirer ou y renommer
rend `Locked`, sans rien révéler.

Lister et métadonnées **datés** (mot 2 = 1, 0.20.0) : la réponse porte la
création et la modification (§ 4) ; mot 2 = 0 garde la forme d'avant, que
les clients d'avant 0.20.0 envoient encore. Toute autre valeur :
`BadRequest`.

**Espace** (0.20.0) : ce que le client peut encore écrire. Le volume
(taille et libre) et le compte de son domaine (limite et usage, octets et
objets). Ce qu'il peut écrire est le moindre du libre et de `limite −
usage` (`Space::available`). Le libre est déjà diminué de ce que le
domaine doit laisser aux autres (plancher des libérations, réserve,
réserves des autres domaines, 5.11 de la conception) : c'est ce qu'une
écriture prendra avant `NoSpace`, à quelques blocs de métadonnées près. Un
volume en lecture seule annonce 0 libre. Volume étranger (ext4) :
`Unsupported`.

**Copier** (0.20.0) : le service copie `longueur` octets de la source, à son
décalage, vers la destination, au sien, sans que les octets passent par le
client. Vérifié comme une lecture et une écriture : deux poignées du
client, deux fichiers (`NotAFile`), destination ouverte en écriture
(`Denied`) ; dans un même fichier, deux plages qui se chevauchent sont
refusées (`BadRequest`) ; `décalage + longueur` tient dans 64 bits
(`TooLarge`). Rend le nombre copié : moins que demandé quand la source
finit (0 : déjà finie ; jamais plus que la source n'avait au début de
l'appel, même copiée sur elle-même plus loin), ou quand un refus survient
en cours de route — ce qui est copié l'est, et le refus revient, sans
effet, à l'appel suivant. Chaque pas de 4 Kio est tout ou rien et compte
au quota comme une écriture. L'avancement est le décalage que tient le
client ; annuler, c'est cesser d'appeler.

Renommer déplace dans le sous-arbre du client ; les deux chemins tiennent
ensemble dans 256 octets. Supprimer retire un fichier, ou un dossier vide.

**Supprimer un arbre** (0.21.0, demande 7 de l'explorateur) : retire un
fichier, ou un dossier avec tout ce qu'il contient. Le dossier est
d'abord renommé, dans son parent, sous un nom tu (`.~sfs-` suivi de son
identifiant en 16 chiffres hexadécimaux, `TREE_PREFIX`) : **une**
modification du volume, donc pour tout autre client l'arbre disparaît
d'un coup, et une validation le garde entier ou disparu. Le service le
vide ensuite, des feuilles vers lui, par des suppressions ordinaires,
validant en route quand sa mémoire en attente est pleine — **par parts
bornées** (0.22.0, constat A11 de l'audit du 2026-12-24) : la demande est
acquittée dès le renommage, et le service fait ensuite au plus 64 pas de
vidage (`TREE_STEPS`) à chaque demande qu'il sert, de qui que ce soit.
Aucune demande ne tient donc le service plus longtemps que ces 64 pas ;
en contrepartie, **quota et espace reviennent au compte au fil des
demandes suivantes**, plus à la réponse (un client qui supprime un grand
arbre pour faire de la place peut recevoir `NoSpace` ou `QuotaExceeded`
quelques demandes encore). Le service se souvient de 4 arbres en attente
par appelant nommé, descendance comprise, et de 4 pour le droit commun
(`GRAVES_PER_ORIGIN`), 68 en tout au plus (`GRAVES_MAX`) ; chaque arbre
avance à son tour, un petit n'attend pas la fin d'un grand. Les autres,
comme ce que laisse une coupure (service tué, courant), restent un
dossier tu, à moitié vide, que le **listage suivant** du parent remet en
file. **Le préfixe `.~sfs-` est réservé au service** sur un volume
Ardoise : toute demande d'un client dont un chemin a une composante qui
commence ainsi est refusée — `InvalidName` pour ce qui créerait ce nom
(ouverture avec `CREATE`, création de dossier, arrivée d'un renommage),
`NotFound` pour ce qui le chercherait (ces dossiers sont tus) —, sauf si
le nom cherché est celui d'un **fichier** : le service n'en fait pas, un
volume d'avant la 0.22.0 peut en porter, et il se lit, se renomme (vers un
nom permis) et se supprime. Un nom
tu déjà pris sur le disque (image écrite hors ligne) fait prendre au
service le suivant (`-01` à `-0f` ajoutés), si bien que le vidage ne
dépend d'aucun nom qu'un client ou une image pourrait occuper. Le
suffixe `.~sfs` reste réservé lui aussi. Un vidage arrêté par `Io`
laisse le dossier tu, repris au listage suivant ; arrêté par `Locked`
(volume reverrouillé), l'arbre reste en file et reprend au
déverrouillage. L'activation du chiffrement, qui reformate, vide la
file. Chaque part
repart du haut de l'arbre (rien n'est retenu d'une demande à l'autre) : un
sous-dossier rencontré à 32 niveaux est **remonté** au pied de l'arbre
supprimé, sous son nom tu, au lieu d'être descendu, de sorte qu'un arbre
plus profond qu'une part est vidé quand même. Un « arbre » qui n'en est
pas un (image falsifiée) sort de la file après quatre pas par objet
possible du volume.

**Version d'un dossier** (0.21.0, demande 8 de l'explorateur) : un nombre
qui change dès qu'une entrée du dossier est créée, retirée, renommée (au
départ comme à l'arrivée), écrite, taillée ou copiée par n'importe quel
client, et qui ne change pas sinon. Un explorateur le demande à
intervalles (un aller-retour, aucune lecture du volume) et ne relit le
dossier que s'il a changé. Le nombre ne se compare qu'à lui-même : il est
tenu en mémoire par le service, change à son redémarrage, au
verrouillage, au déverrouillage et à l'activation, et quand plus de
4 096 dossiers ont changé depuis le dernier oubli (alors tous changent
une fois). Il peut donc changer sans modification, jamais rester égal
après une modification faite par ce service. Pas de flux d'événements :
une file par client aurait demandé de la mémoire et un mécanisme de
réveil, et un nombre suffit pour se rafraîchir. Poignée d'un fichier :
`NotADirectory`.

Lire un lien rend sa cible telle qu'elle est rangée, sans l'interpréter ni
la suivre : ce qu'elle désigne se rouvre par un chemin, que le service
confine comme tout autre. Une cible de plus de 256 octets est refusée
(`TooLarge`) ; ce qui n'est pas un lien, `NotALink`. Un lien ou un objet
d'un autre genre (périphérique, tube) ne s'ouvre pas : `NotAFile`, ou
`NotADirectory` si un dossier était demandé.

Synchroniser valide tout ce que le service a accepté, de tous les clients :
au retour c'est durable (autant que le périphérique le promet). Sans cela,
une modification est visible aussitôt mais n'est validée que lorsque le
service le décide (il le fait quand sa mémoire de modifications en attente
est pleine).

## 4. Réponses

Mot 0 : l'état. 0 : fait. Sinon le code d'un refus, les mots 1 à 3 nuls,
aucune donnée ; **un refus est sans effet**.

| Réponse | Mot 1 | Mot 2 | Mot 3 | Données |
|---|---|---|---|---|
| fait | | | | |
| ouvert | poignée | genre | taille | |
| octets | longueur | | | les octets |
| écrit | nombre, 1 à 256 | | | |
| entrée | genre | taille | date | nom |
| entrée datée (0.20.0) | genre + taille × 256 | création | modification | nom |
| fin | 0 | | | |
| métadonnées | genre | taille | date | |
| métadonnées datées (0.20.0) | genre + taille × 256 | création | modification | |
| espace (0.20.0) | taille du volume (octets) | libre (octets) | | limite, usage, limite d'objets, objets (4 × 8 octets LE) |
| copié (0.20.0) | nombre, 0 à 1 Mio | | | |
| version (0.21.0) | le nombre (64 bits) | | | |
| synchronisé | génération | | | |
| dérivé | 1 (une poignée jointe) | | | |

Genre : 1 fichier, 2 dossier, 3 lien symbolique, 4 autre (périphérique,
tube, prise : listé, jamais ouvert). Les genres 3 et 4 ne viennent que
d'un volume étranger. Taille : octets d'un fichier, entrées d'un
dossier. Date : dernière modification, à l'horloge du service (ns).
Réponse datée : genre et taille partagent le mot 1 (genre dans l'octet
bas, taille au-dessus : une taille de 2⁵⁶ octets ou plus n'est pas
encodable, le service refuse `TooLarge`) ; création et modification en
nanosecondes UTC, **0 = inconnue** (pas d'heure UTC quand elle a été
écrite, nœud d'avant 0.20.0, ou volume étranger qui ne la garde pas : ext4
sans `i_crtime` lu). Aucune date n'est inventée ; la modification peut
précéder la création si l'horloge a reculé. Pas de date d'accès.

| Code | Refus | Sens |
|---:|---|---|
| 1 | `BadRequest` | demande mal formée |
| 2 | `BadHandle` | poignée nulle, inconnue, fermée, d'un autre client ou d'avant une relance |
| 3 | `NotFound` | objet ou nom absent |
| 4 | `Exists` | le nom existe déjà |
| 5 | `NotADirectory` | un dossier était attendu |
| 6 | `NotAFile` | un fichier était attendu |
| 7 | `NotEmpty` | le dossier n'est pas vide |
| 8 | `InvalidName` | nom ou chemin invalide |
| 9 | `NoSpace` | plus de place |
| 10 | `QuotaExceeded` | quota du domaine dépassé : octets ou fichiers (0.18.0 : celui du client, § 2.2.1) |
| 11 | `ReadOnly` | volume en lecture seule |
| 12 | `TooLarge` | au-delà des limites du format ou de 64 bits |
| 13 | `TooManyHandles` | 16 poignées déjà tenues, ou (appelant sans droit à son nom) 8 clients en tiennent |
| 14 | `Denied` | pas de droit, droit en lecture seule, poignée ouverte en lecture |
| 15 | `Corrupted` | volume abîmé à cet endroit |
| 16 | `Io` | le périphérique a échoué |
| 17 | `Limit` | la demande coûterait trop de travail ou de mémoire |
| 18 | `InvalidMove` | dossier déplacé dans son sous-arbre, ou vers un autre domaine |
| 19 | `NotALink` | un lien symbolique était attendu |
| 20 | `Unsupported` | le volume (étranger) porte ce que le service ne sait pas lire ; ou volume en clair pour une demande de clés |
| 21 | `Locked` | contenu chiffré, volume verrouillé (0.19.0) ; ou dossier aux noms chiffrés (0.21.0) |
| 22 | `BadSecret` | le secret n'ouvre aucun emplacement de clé |
| 23 | `NoEntropy` | pas d'aléa : rien de ce qui en demandait ne s'écrit, l'image est celle d'avant (activation comprise), le service reste inscriptible |
| 24 | `Integrity` | contenu chiffré modifié ou déplacé : refusé, rien n'en est rendu |
| 25 | `Unsettled` | changement de phrase d'issue incertaine (0.22.0) : le périphérique n'a pas confirmé, l'ancienne phrase ou la nouvelle ouvrira au démarrage suivant ; garder les deux (une rotation le dit par le mot 2 de sa réponse, avec sa clé de secours) |

## 5. Le client

```rust
let mut client = ardoise_proto::Client::new(link);     // `link` réalise `Link`
let file = client.open(b"notes/a.txt", OpenFlags::WRITE.union(OpenFlags::CREATE))?;
client.write(file.handle, 0, b"bonjour")?;              // coupe en messages
client.close(file.handle)?;
client.sync()?;
```

`Link` est une seule fonction : envoyer quatre mots et des données, rendre
quatre mots et des données. Pour une dérivation, `call_taking` accepte en
plus une poignée dans la réponse (le mot `BUFFER_ACCEPT` du tampon) et la
rend ; `discard` ferme celle qu'une réponse hostile porterait sans raison
(`Client::derive`, `Client::private`, `Client::release`). Sur Basalte : `call(endpoint,
message_info(len, 0, LABEL, false), words)`, les données à l'octet 0 du
tampon de messages, la longueur de la réponse dans les bits 0 à 8 du mot
`info` rendu (modèle : `services/rt` de ce dépôt).

Le client n'alloue pas. Ses erreurs : `Link` (le transport a échoué, rien
ne dit si la demande a eu un effet), `Refused(Status)`, `Malformed` (la
réponse n'est pas du protocole), `Unsendable` (la demande n'est pas
partie).

### 5.1 Ce qu'un éditeur de texte y trouve

Tout ce qu'il faut pour enregistrer un document est dans la version 1, et
tenu par un essai contre un tampon tenu à côté
(`an_editor_saves_a_document_piece_by_piece`, `ardoise-serve`) :

- **écrire une partie** : `écrire` à n'importe quel décalage ne touche que
  ces octets ; à cheval sur la fin, le fichier s'allonge ; au-delà de la
  fin, l'intervalle se lit comme des zéros ;
- **tailler** : raccourcir ôte la fin, qui ne revient pas si l'on
  rallonge (des zéros) ; `TRUNCATE` à l'ouverture vide le fichier ;
- **synchroniser** : rend la génération validée, qui croît à chaque
  validation qui a quelque chose à valider ;
- **remplacer d'un coup** : voir § 5.2.

Ce qu'il n'y trouve pas : une écriture de plus de 256 octets en un message
(le client coupe : 100 Kio font 400 appels, et un refus en cours de route
laisse le début écrit) ; un verrou entre deux clients du même fichier ; une
synchronisation d'un seul fichier (elle valide tout).

Depuis 0.20.0, `stat`, `stat_path` et `next_entry` envoient toujours la
forme datée : `Metadata { kind, size, created, modified }`, les dates en
`Option<u64>` (`None` : inconnue). `space()` et `copy_range(from,
from_offset, to, to_offset, len)` portent les opérations 22 et 23.

### 5.1.1 Gros fichiers et copies : `stage`, `install`, `abandon` (0.20.0)

```rust
let staged = client.stage(b"Documents/film.mkv")?;     // ouvre `film.mkv.~sfs`
for (at, piece) in source_pieces() {                   // barre d'avancement : `at`
    client.write(staged.handle, at, piece)?;            // ou `copy_range` côté service
    if at % (32 << 20) == 0 { client.sync()?; }         // valider en route
}
client.install(&staged, replace)?;                      // renommage atomique, puis fermeture
client.sync()?;
// Annuler : client.abandon(staged) — ferme et supprime le fichier d'à côté.
```

Le fichier s'écrit sous le nom d'à côté (§ 5.2), tu dans les listages ;
`install` le renomme sous le nom final en une validation (`replace` :
remplacer un fichier existant, sinon `Exists`) puis le ferme. Un refus
d'`install` ne change rien et laisse `staged` ouvert. Un nom d'à côté
resté d'une copie morte est retiré par `stage` (création exclusive refusée
`Exists`, puis suppression et réouverture) ou par le premier listage de son
dossier où plus personne ne le tient. Après une coupure de courant, le nom
final est l'ancien contenu entier ou le nouveau entier, jamais un début
(essai `ardoise-sim` `tests/gros.rs`, toutes les coupures). Limite réelle
d'un fichier : conception, 6.1.1.

### 5.2 Remplacer un contenu entier : `Client::replace`

**Qui enregistre un document entier n'ouvre pas son fichier avec
`TRUNCATE`** : le fichier serait vide dès l'ouverture, et une écriture
refusée ou coupée ensuite (volume plein, service tué) le laisserait vide
ou à moitié écrit. C'est une perte de données, et le protocole ne peut
pas la rattraper après coup.

```rust
client.replace(b"notes/a.txt", contenu)?;   // l'ancien, ou le nouveau en entier
client.sync()?;                              // durable
```

`replace` n'ajoute aucune demande au protocole ; il enchaîne des demandes
de la version 1, qu'un service d'avant sert donc déjà :

1. ouvrir `chemin.~sfs` avec `CREATE`, `EXCLUSIVE` et `WRITE` (s'il
   existe — reste d'un remplacement mort en route — le supprimer, puis
   rouvrir) ;
2. y écrire tout le contenu ;
3. `renommer` `chemin.~sfs` en `chemin`, avec « remplacer » ;
4. fermer, en dernier : tant qu'il porte son nom d'à côté, le fichier est
   tenu par une poignée.

Le renommage remplaçant est **une** modification du volume à copie sur
écriture : avant lui le nom désigne l'ancien contenu, après lui le
nouveau, et une coupure de courant rend l'un ou l'autre (campagne de
coupures d'`ardoise-sim`). Tant que l'étape 3 n'a pas réussi, l'ancien
contenu n'a pas été touché.

**Les noms qui finissent par `.~sfs` sont réservés** sur un volume
Ardoise. Le service (depuis la 0.12.0) les tait dans les listes, et quand
une liste en rencontre un que plus aucune poignée ne tient — le reste d'un
client ou d'un service mort en route — il le retire, quel que soit le
droit de celui qui liste. Un remplacement en cours est tenu par sa
poignée : tu, jamais retiré. Seuls les fichiers sont concernés, et
seulement ce suffixe en fin de nom. Sur un volume ext4, rien de cela : un
tel nom y est un fichier comme un autre, listé.

Les essais ont été vus rouges, chacun pour sa raison, sous trois défauts
plantés à la main dans `replace` : sans le renommage (le nouveau contenu
n'arrive jamais), en écrivant droit dans la cible vidée (fichier vide
après une coupure : la perte de données d'origine), sans le ménage après
un refus (le reste traîne). `replace` ne valide pas : il n'y a pas de
`sync` à y sauter, c'est à l'appelant de le demander.

Tenu par trois essais d'`ardoise-serve` : contenu installé en entier et
rien qui traîne ; **volume plein au milieu** (ancien contenu intact,
validé ou non, fichier d'à côté retiré, volume encore utilisable) ;
**transport coupé à chacun des appels**, comme un service tué (ancien
contenu intact tant que le renommage n'est pas arrivé, reste repris au
remplacement suivant). Deux autres tiennent le ménage : restes tus puis
retirés, remplacement en cours tu et laissé ; dossier plein de restes
tenus : `Limit`, pas une boucle.

Limites, dites :

- le chemin fait 125 octets au plus (`REPLACE_PATH_MAX`) : les deux
  chemins du renommage tiennent dans un message ; au-delà, `Unsendable`,
  et rien n'est fait ;
- il faut la place de l'ancien et du nouveau contenu à la fois ;
- après la mort du **client** en route, le service n'en sait rien : la
  poignée reste prise, donc `chemin.~sfs` reste (tu dans les listes,
  mais il occupe sa place) jusqu'au prochain remplacement de `chemin` ou
  à la relance du service ; un dossier qui ne contient plus que cela se
  liste vide et refuse d'être supprimé (`NotEmpty`) ;
- une demande de liste tait 64 restes au plus (`SWEEP_MAX`) ; au-delà —
  il faut autant de remplacements en cours dans un même dossier —
  `Limit` ;
- un service d'avant la 0.12.0 ne tait ni ne retire rien : les restes s'y
  voient ;
- deux clients qui remplacent le même fichier au même moment ne sont pas
  départagés : l'un peut échouer, ou installer le contenu de l'autre
  (jamais un mélange dans `chemin` tant que chacun finit d'écrire avant
  de renommer, mais rien ne l'impose). Un remplacement tenu par le
  service (objet temporaire sans nom) lèverait cette limite ; il
  demanderait une demande nouvelle, et n'est pas écrit ;
- `ardoised` sert aujourd'hui un volume en mémoire : si le service est
  tué, tout le volume est perdu avec lui, ancien contenu compris. La
  promesse ci-dessus vaut pour le volume ; elle ne vaudra pour l'utilisateur
  que sur un disque.

## 6. Limites dites

- 256 octets par message : une lecture de 1 Mio coûte 4 096 appels. Une
  mémoire partagée par poignée ouverte est la suite prévue ; elle
  s'ajoutera sans changer ces messages.
- Le service n'apprend pas la mort d'un client : ses poignées restent
  prises jusqu'à la relance du service.
- Un volume ext4 est servi en **lecture seule** : toute modification et
  la synchronisation rendent `ReadOnly` ; la taille d'un dossier y vaut 0 ;
  un nom qui n'est pas un nom du protocole (UTF-8 invalide) n'y est ni
  listé ni trouvé ; lister un dossier le parcourt en entier à chaque
  entrée (un dossier ext4 n'est pas trié), sous le budget d'une demande :
  un très grand dossier rend `Limit`.
- Pas de création de liens, pas de droits par fichier, pas d'heure de création, pas
  d'espace libre : rien de cela n'est dans la version 1.
- Ajouts de la 0.8.0, sans changer ce qui précédait : demande 12, genres
  3 et 4, refus 19 et 20. Un client d'avant ne les rencontre pas chez
  `ardoised` (un volume Ardoise n'a ni lien ni objet d'un autre genre) ;
  chez un service ext4, il refuse un genre qu'il ne connaît pas
  (`Malformed`) : il faut le client de la 0.8.0.
- Ajouts de la 0.16.0, sans changer ce qui précédait : demandes 13 et 14,
  réponse « dérivé ». Le droit d'un appelant d'`init` reste une table du
  service ; la poignée dérivée est la poignée de dossier transmissible
  (section 2.1).
- Ajout de la 0.17.0, sans changer ce qui précédait : demande 15 (dossier
  privé, section 2.2), réponse « dérivé ». Un client d'avant ne l'envoie
  pas ; un service d'avant la refuse (`BadRequest`, opération inconnue).
  Un service sans table des clients se comporte comme avant. Avec une
  table, un client `prive` voit son dossier privé à la place de `home` :
  c'est la table, choix de l'assemblage, qui change ce qu'il voit, pas le
  protocole.
- Ajouts de la 0.19.0, sans changer ce qui précédait : demandes 16 à 21,
  refus 21 à 24, suffixe `+cles` de la table. Un service d'avant les
  refuse (`BadRequest`) ; un client d'avant ne les envoie pas, et ne
  rencontre `Locked` que sur un volume chiffré, qu'un `ardoised` d'avant
  refuse de toute façon (bit incompatible).
