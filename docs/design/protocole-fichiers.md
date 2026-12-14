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
  tampon de messages du fil). Aucune poignée du noyau ne voyage.
- L'identité d'un client est l'étiquette que le noyau joint à son appel
  (posée par `init` sur sa poignée d'appel : son rang dans le manifeste).
  Le client ne peut pas la changer.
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

Une **poignée** désigne un objet ouvert : un nombre de 32 bits non nul,
choisi par le service, valable pour le seul client qui l'a reçue. Au plus
16 par client ; au plus 8 clients en tiennent à la fois (un client qui a
tout fermé ne compte plus). Une poignée fermée ne revaut jamais. Elle suit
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
| 6 | lister | poignée | | | nom précédent, ou rien | une entrée, ou fin |
| 7 | métadonnées | poignée, ou 0 | | | chemin si le mot 1 vaut 0 | genre, taille, date |
| 8 | créer un dossier | | | | chemin non vide | fait |
| 9 | renommer | longueur du départ | 1 : remplacer | | départ puis arrivée, accolés | fait |
| 10 | supprimer | | | | chemin non vide | fait |
| 11 | synchroniser | | | | | génération |
| 12 | lire un lien | | | | chemin non vide | octets : la cible |

Drapeaux d'ouverture : `CREATE` 1, `EXCLUSIVE` 2, `TRUNCATE` 4,
`DIRECTORY` 8, `WRITE` 16. `DIRECTORY` s'emploie seul (ouvrir un dossier
pour le lister) ; `CREATE` et `TRUNCATE` demandent `WRITE` ; `EXCLUSIVE`
demande `CREATE`. Sans `DIRECTORY`, un dossier est refusé (`NotAFile`) ;
avec, un fichier l'est (`NotADirectory`). Une ouverture refusée ne crée ni
ne vide rien.

Lire rend moins d'octets que demandé à la fin du fichier seulement. Écrire
écrit tout ou rien ; `décalage + longueur` tient dans 64 bits (`TooLarge`).

Lister rend l'entrée dont le nom suit, dans l'ordre des octets, le nom
donné : le client repasse le dernier nom reçu. Le parcours n'a donc pas
d'état chez le service, survit aux créations et suppressions faites entre
deux appels, et avance toujours (le client refuse un nom qui ne suit pas
le précédent).

Renommer déplace dans le sous-arbre du client ; les deux chemins tiennent
ensemble dans 256 octets. Supprimer retire un fichier, ou un dossier vide.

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
| fin | 0 | | | |
| métadonnées | genre | taille | date | |
| synchronisé | génération | | | |

Genre : 1 fichier, 2 dossier, 3 lien symbolique, 4 autre (périphérique,
tube, prise : listé, jamais ouvert). Les genres 3 et 4 ne viennent que
d'un volume étranger. Taille : octets d'un fichier, entrées d'un
dossier. Date : dernière modification, à l'horloge du service (ns).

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
| 10 | `QuotaExceeded` | quota du domaine dépassé |
| 11 | `ReadOnly` | volume en lecture seule |
| 12 | `TooLarge` | au-delà des limites du format ou de 64 bits |
| 13 | `TooManyHandles` | 16 poignées déjà tenues, ou 8 clients en tiennent |
| 14 | `Denied` | pas de droit, droit en lecture seule, poignée ouverte en lecture |
| 15 | `Corrupted` | volume abîmé à cet endroit |
| 16 | `Io` | le périphérique a échoué |
| 17 | `Limit` | la demande coûterait trop de travail ou de mémoire |
| 18 | `InvalidMove` | dossier déplacé dans son sous-arbre, ou vers un autre domaine |
| 19 | `NotALink` | un lien symbolique était attendu |
| 20 | `Unsupported` | le volume (étranger) porte ce que le service ne sait pas lire |

## 5. Le client

```rust
let mut client = ardoise_proto::Client::new(link);     // `link` réalise `Link`
let file = client.open(b"notes/a.txt", OpenFlags::WRITE.union(OpenFlags::CREATE))?;
client.write(file.handle, 0, b"bonjour")?;              // coupe en messages
client.close(file.handle)?;
client.sync()?;
```

`Link` est une seule fonction : envoyer quatre mots et des données, rendre
quatre mots et des données. Sur Basalte : `call(endpoint,
message_info(len, 0, LABEL, false), words)`, les données à l'octet 0 du
tampon de messages, la longueur de la réponse dans les bits 0 à 8 du mot
`info` rendu (modèle : `services/rt` de ce dépôt).

Le client n'alloue pas. Ses erreurs : `Link` (le transport a échoué, rien
ne dit si la demande a eu un effet), `Refused(Status)`, `Malformed` (la
réponse n'est pas du protocole), `Unsendable` (la demande n'est pas
partie).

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
- Le droit d'un appelant est une table du service, pas encore une poignée
  de dossier transmissible (plan A.4).
