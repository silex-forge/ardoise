# Chiffrement au repos du volume d'Ardoise — note de conception

*2026-12-22. Note de conception, écrite avant le code ; le reste de la
conception vit dans [`conception.md`](conception.md) (§5.13). Les
décisions de l'utilisateur sont en §11, et ce que livre l'étape 1
(Ardoise 0.19.0) en §12 : là où le code s'écarte de ce qui précède, §12
fait foi.*

**Pourquoi maintenant.** L'audit de Silex (L7) relève que les phrases Wi-Fi
de `reseau` sont **en clair au repos** dans `prive/reseau/.reseau`, sur la
partition d'essai. Depuis 0.17.0, aucun autre service ne les atteint par le
protocole (QO-7). Mais quiconque lit le disque les lit. Le format v2 a
réservé la place d'un chiffrement authentifié (conception §5.13, décisions
du 2026-12-11). Cette note dit comment l'occuper : ce qu'on protège, avec
quelle clé, à quel coût, et par quels essais on le prouve.

Données d'entrée vérifiées :
- Ardoise 0.18.0 (`05caa75`) ;
- Onyx 0.16.1 (`d9b3149`), dont le `README` et `docs/design/feuille-de-route.md` §3 ;
- Obsidienne 0.2.12, dont la conception D9 (hiérarchie de clés) et D15 (anti-retour).

---

## 1. Ce qu'on protège, et contre qui

| Attaquant | Protégé ? | Comment, ou pourquoi pas |
|---|---|---|
| **V1 — vol du disque éteint** (portable perdu, disque retiré, image copiée) | **oui, pour le contenu des domaines chiffrés** | AEAD par étendue, clé jamais écrite en clair |
| V2 — disque modifié puis rendu (« femme de chambre », hors ligne) | **en partie** | une étendue forgée, déplacée d'un objet, d'un bloc ou d'un volume à l'autre est refusée ; une **version ancienne** d'une étendue, rejouée par ses métadonnées, ne l'est pas (§4.3) ; le **volume entier remplacé par un volume en clair**, ou son drapeau « chiffré » retiré avec la table des domaines, est servi en clair sans refus (voir plus bas : rien sur le disque ne le ferme) |
| V3 — retour du disque entier à une image ancienne | **non** | aucun état hors du disque n'existe pour le voir ; il faudra un compteur monotone matériel (TPM, plus tard), comme Obsidienne D15 |
| V4 — noyau, `ardoised` ou pilote compromis **pendant** que le volume est ouvert | **non** | ils tiennent les clés ou le clair ; hors champ par construction |
| V5 — mémoire lue à froid, canaux auxiliaires | **non** | hors champ d'Onyx (son `README`, « ce qu'Onyx ne garantit pas ») |
| M1 à M4 (conception §2.1) | inchangé | le chiffrement **ajoute** à ces défenses, il n'en retire aucune : sans clé, `check` vérifie toujours tout ce qui n'est pas chiffré |

La promesse tient en une phrase. **Un voleur du disque éteint ne lit ni le
contenu des fichiers d'un domaine chiffré, ni la phrase, ni la clé ; il ne
peut pas y glisser un contenu de son choix sans que la lecture le refuse.**
Il voit toujours la forme du volume (§7).

**Ce que cette phrase exige du moteur (0.21.7, audit du 2026-12-24, constat
A1).** Les étendues et les noms scellés ne se forgent pas sans la clé, mais
le **nœud** d'un objet (drapeau « chiffré », nonce, domaine, parent) n'est
gardé que par des sommes CRC32C, que n'importe qui recalcule. Jusqu'à la
0.21.6, qui écrivait le disque éteint pouvait retirer le drapeau et le nonce
d'un fichier chiffré et y poser un contenu en ligne de son choix : la
lecture le rendait sans refus, et la réécriture suivante partait **en
clair**. La règle « un fichier est scellé si et seulement si son domaine
chiffre » n'existait que dans `check`, que le service ne lance pas. Elle
est maintenant appliquée à l'exécution, par trois contrôles :

1. **à chaque entrée de dossier suivie** (recherche d'un nom, listage) : le
   nœud désigné a le genre de l'entrée et ce dossier pour parent ; sous un
   dossier aux noms scellés, il est du **même domaine** et **scellé** lui
   aussi (fichier : contenu ; dossier : noms). Refus : `Corrupted`
   (`CipherMismatch`, `BadParent`, `BadObjectKind`) ;
2. **à chaque lecture ou modification d'un contenu** par l'écrivain, qui
   tient la table des domaines : fichier scellé si et seulement si son
   domaine chiffre, dossier aux noms scellés seulement dans un domaine qui
   chiffre. Le lecteur seul (`Filesystem`) applique la même règle aux
   domaines dont il tient la clé ;
3. **par construction** : un objet tenu par un dossier aux noms scellés ne
   change plus de domaine (`CrossDomain`), et rien n'entre par renommage
   sous un tel dossier qui ne soit scellé et de son domaine.

Le service ne donne de droit que sur des dossiers scellés d'un domaine
chiffré (0.21.4). Tout ce qu'un client atteint **sous** le dossier du haut
de son compte passe donc par la règle 1. Ce dossier du haut, lui, est
désigné par un nom **en clair** (`home` à la racine, `prive/<nom>`) : la
règle 1 n'y confronte que le genre et le parent. `check` applique les mêmes
règles.

**Le dossier du haut d'un compte est lié à qui il sert (0.21.8, relecture
de la 0.21.7, M1).** Jusqu'à la 0.21.7, échanger hors ligne deux entrées du
dossier clair `prive` donnait à une application le dossier privé scellé
d'une autre, lu et écrit sous la bonne clé. Deux liens ferment l'échange,
sans changer le format ni rien garder hors du disque :

- **le compte est à quelqu'un** : l'enregistrement du domaine porte son
  propriétaire (champ `application`), tiré du **nom** de qui le compte sert
  (`home` pour le compte commun, le nom du client sinon) par une dérivation
  d'Onyx à étiquette propre, salée par l'UUID du volume, jamais nulle. Ce
  champ entre depuis la 0.19.0 dans la dérivation de la clé du domaine. Le
  service refuse un compte trouvé à un autre ; réécrire le champ change la
  clé, et plus rien du domaine ne s'ouvre. Le rang du client dans le
  manifeste n'y entre pas : il bouge d'une version du système à l'autre
  (seconde relecture, N1). Renommer un client, en revanche, lui fait perdre
  son compte ;
- **le dossier est à quelqu'un** : le nonce du dossier du haut est une
  fonction publique du volume, du dossier et du nom de qui il sert (`home`,
  ou le nom du client). Il est posé tant que le dossier est vide, exigé dès
  qu'il ne l'est plus ; la clé des noms du dossier en dérive, donc le
  réécrire rend tous ses noms illisibles (essai : le compte est alors
  accepté, mais rien ne se liste ni ne se lit). C'est ce qui sépare les
  dossiers privés de deux clients `partage`, qui ont le même domaine et la
  même clé ;
- **le volume sait que ses comptes sont liés** (seconde relecture, N2) : la
  version de la clé maîtresse d'un volume activé depuis la 0.21.8 porte le
  bit 31. Cette version est dans les données associées de chaque
  emplacement de la table des clés et dans la dérivation de chaque clé de
  domaine : seul qui tient la phrase ou la clé de secours l'écrit. Sur un
  tel volume, un compte chiffré **sans propriétaire** est refusé : remettre
  hors ligne un propriétaire à zéro et vider le dossier n'en fait pas un
  « compte d'avant ». Retirer la marque donne un volume que la phrase
  n'ouvre plus. Verrouillé, la marque est lue telle quelle (non
  authentifiée), et sur sa foi le compte fait au démarrage crée des
  domaines, pose des liens et retire le dossier **vide** d'un compte
  refusé (il est refait, neuf et lié, à l'admission suivante ; le service
  le dit au journal). Aucun contenu d'un domaine chiffré ne s'écrit ni ne
  se lit avant le déverrouillage, qui échoue si la marque a été touchée :
  aucune conséquence trouvée. Déverrouillé, c'est la version de
  l'emplacement ouvert qui fait foi. La rotation compte sur les 31 bits
  bas et garde la marque : un volume d'avant ne l'atteint jamais.
- **`home` et `prive` ne sont pas des noms de client** : `home` est le nom
  sous lequel le compte commun est lié ; un client de ce nom aurait son
  propriétaire et son lien (troisième relecture, m1).

Les liens se vérifient sans clé, au démarrage, volume verrouillé. Limites,
dites sans détour :

- un volume **activé avant la 0.21.8** n'a pas la marque : ses comptes
  (propriétaire zéro) ne sont liés à personne, ils sont servis comme avant
  et l'échange y reste possible. Un client ajouté depuis y reçoit un compte
  lié, mais on peut lui substituer hors ligne le dossier d'un compte
  d'avant, accepté : **sur un volume d'avant, personne n'est protégé de
  l'échange**. Le remède est de reformater **avec une phrase nouvelle**
  (rendre la partition vierge, puis activer). Nouvelle, parce qu'un
  emplacement de clé n'est lié qu'à l'UUID, à son rang et à sa version :
  qui a copié le disque avant peut remettre l'ancienne image, que
  l'ancienne phrase ouvre — le volume d'avant revient, non lié, sans que
  rien le signale sinon la ligne du journal du service (« encrypted volume
  made before 0.21.8 ») ; c'est le retour à une image ancienne (§4.3),
  qui annule ici le remède. Aucune garde n'est possible à l'activation :
  elle n'a lieu que sur un volume en clair, l'ancienne table n'est plus
  là pour y essayer la phrase. Une
  migration sur place est faisable et n'est pas faite : lier un compte,
  c'est changer la clé de son domaine et celle des noms de son dossier,
  donc tout resceller ; une rotation de la clé maîtresse qui écrirait en
  même temps propriétaires, nonces liés et marque le ferait, sous la
  phrase ;
- un dossier du haut **vidé hors ligne** de toutes ses entrées puis
  échangé est accepté vide dans le compte commun, et lié à son nouveau
  client ; entre comptes gardés il est refusé, retiré puis refait vide.
  C'est une suppression (non couverte, voir plus bas), pas une lecture ;
  l'ancien contenu reste lié à son nom et n'est rendu à personne d'autre ;
- un client qui **change d'espace** dans le manifeste (`prive` ↔
  `partage`) ne retrouve pas son ancien dossier, plein, qui ne change pas
  de domaine : lui seul est écarté, rien n'est écrit, le dossier reste.

**Le drapeau « chiffré » du volume n'est gardé que par une somme (limite,
relecture de la 0.21.7, M3).** Qui écrit le disque éteint peut retirer le
drapeau du superbloc. Depuis la 0.21.8, l'écrivain refuse de monter un
volume qui dit ne pas chiffrer alors que l'un de ses domaines chiffre
(`Corrupted`, `CipherMismatch`) : le service ne le sert pas en clair. Cela
n'arrête pas qui réécrit aussi la table des domaines, ou **remplace le
volume entier par un volume en clair** de son choix (un `prive/reseau/…`
préparé d'avance) : le service le sert, les applications lisent ce qu'il
contient, et ce qu'elles écrivent ensuite part en clair. Le seul signe est
que la phrase n'est plus demandée. Rien sur le disque ne peut fermer ce
cas ; ce qui le fermerait est hors d'Ardoise : un état gardé ailleurs que
sur ce disque (« ce volume a été vu chiffré », son UUID, dans une variable
du micrologiciel ou sur un autre support) qui fasse refuser de le servir en
clair, ou à tout le moins un bureau qui dise à l'écran, à chaque démarrage,
qu'un volume n'est pas chiffré.

Ce qui reste vrai et n'est pas couvert : le nœud n'est toujours pas
authentifié. Qui écrit le disque éteint peut **retirer** un fichier ou un
dossier, remettre une **version ancienne** (§4.3), ou rendre un dossier
illisible (toute entrée refusée fait refuser le listage entier : le défaut
se voit, il ne se contourne pas ; il se répare hors ligne, par `ardoise
detache`, qui retire la seule entrée fautive sans toucher l'objet, puis
`ardoise libere`, qui rend l'objet resté orphelin et ce qu'il contient —
le service, lui, n'offre ces réparations à personne). Un
dossier aux noms clairs d'un domaine chiffré (entré plein dans le domaine,
ou d'un volume 0.19/0.20) n'exige rien de ce qu'il tient au-delà de la
règle 2 ; le service n'y donne aucun droit. Le lecteur seul (`Filesystem`,
l'outil de l'hôte) applique la règle 2 même **verrouillé** (0.21.8) : il
relit l'enregistrement du domaine du fichier (un seul, sous le budget de
l'appelant) et refuse le contenu en clair d'un fichier d'un domaine qui
chiffre, ou d'un domaine absent de la table ; table illisible ou budget
épuisé : l'erreur, jamais le contenu. La règle n'arrête que la
falsification qui laisse le domaine en place : un nœud réécrit « sans
nonce, domaine 0 » sous un dossier aux noms clairs est servi, verrouillé ou
non, et la table n'étant gardée que par une somme, qui la réécrit aussi
passe (c'est la limite du drapeau, plus haut) ; le service, lui, passe par
l'écrivain. Lier le drapeau de l'enfant
dans les données associées du nom scellé fermerait aussi ces cas : c'est un
changement de format, non fait ici. Une image où un dossier est nommé deux fois est refusée à la
seconde rencontre du dossier par les reprises du démarrage (0.21.8) ; la
borne d'un pas par objet possible du volume reste en filet pour les autres
formes.

## 2. Trois variantes

### A — Volume entier, sous Ardoise (couche bloc)

Un relais entre `quartz-partd` et `ardoised` chiffrerait chaque secteur,
comme dm-crypt et LUKS.
- *Pour* : tout est caché, métadonnées et noms compris. Ardoise ne change pas.
- *Contre* :
  - **Pas de place pour un nonce ni pour une étiquette** dans un bloc de 4 Kio. Il faut donc un chiffrement qui garde la longueur (XTS, Adiantum). C'est un chiffrement **non authentifié et malléable**, à nonce dérivé du numéro de secteur. Onyx 0.16.1 n'offre ni l'un ni l'autre. Il interdit même par construction un nonce choisi.
  - Il faudrait une **nouvelle primitive non auditée** dans Onyx, ou bien une zone d'étiquettes à part, à journaliser (dm-integrity), qui double les écritures.
  - Une seule clé pour tout. Le volume est illisible **avant** le déverrouillage, système compris.
  - Cela contredit la décision du 2026-12-11 : chiffrement authentifié, par couple utilisateur × application.

### B — Par domaine, étendue par étendue (format réservé) — **recommandée**

C'est ce que le format v2 a préparé (§5.13).
- Chaque **domaine** porte son algorithme (octet 33) et sa version de clé (octets 36..40).
- Chaque **objet** porte son drapeau `ENCRYPTED` et son nonce d'objet (octets 80..96).
- Chaque **étendue** chiffrée fait 72 octets : les 32 octets de §5.8, puis un nonce aléatoire de 24 octets, puis une étiquette de 16 octets (XChaCha20-Poly1305).
- La clé de domaine est **dérivée**, jamais écrite.

Le détail suit en §3 à §6.

- *Pour* :
  - authentifié ;
  - le nonce ne dépend que de l'aléa, ce qui résiste au retour arrière, à l'image copiée et à la panne ;
  - seules primitives : `aead`, `kdf`, `random` et `password` d'Onyx, déjà vérifiées par Wycheproof ;
  - un domaine = une clé, dans le prolongement des bacs à sable ;
  - le système (domaine 0) reste lisible sans clé.
- *Contre* :
  - les métadonnées restent visibles (§7) ;
  - une réécriture partielle coûte la relecture et la réécriture de l'étendue entière ;
  - il faut une interface détachée, sur place, qui n'est pas encore dans Onyx (§8).

### C — Par service, dans l'application

`reseau` chiffrerait lui-même `.reseau`, ou confierait ses phrases à
Obsidienne. Ardoise ne change pas.
- *Pour* : le plus court chemin pour le seul Wi-Fi.
- *Contre* :
  - chaque service refait la cryptographie, sa clé et son déverrouillage ;
  - `home` n'est pas protégé ;
  - Obsidienne n'est pas prête : jalon O.2 en cours, et elle attend la clé d'utilisateur d'`accountd`. Sa conception (§6.1) **compte d'ailleurs sur B** : son domaine « chiffré par `fs` sous la clé de domaine ». C ne la remplace pas, elle la précède.

### Recommandation : B. Ce que ça coûte si elle est fausse

- **Si les métadonnées visibles deviennent inacceptables** (tailles, dates, forme de l'arborescence), A se **pose sous** B sans toucher au format d'Ardoise. On paie alors A en plus ; rien de B n'est perdu.
- **Si la dérivation de la clé de domaine doit changer** à l'arrivée des utilisateurs (§5.4), la version de clé du domaine existe pour cela. Le coût est la réécriture des domaines concernés : un passage de copie (§6), borné par leur quota.
- **Si le nonce aléatoire rangé s'avérait trop cher en place** (+40 octets par étendue), le revers coûterait un format v3. Cette décision est déjà prise par l'écrivain d'Onyx et par celui d'Ardoise ; cette note ne la rouvre pas.

## 3. Granularité, et ce qu'elle change au format

**Unité de clé : le domaine.** **Unité authentifiée : l'étendue**, 1 à 16 blocs.
Une **sous-clé par fichier** est dérivée de la clé de domaine et du nonce
d'objet, comme le propose Onyx (feuille de route §3.1) : une faute ne porte
que sur un fichier.

**Quels domaines sont chiffrés.**
- **Étape 1** : tous les dossiers privés `prive/<nom>` (genre Config), donc `prive/reseau`.
- **Étape 2** : le domaine `home` et le domaine `partage` (genre User).
- **Jamais** : le domaine 0 (système). Le chiffrement est un état du domaine, choisi à sa création. Il change seulement par le passage de §6.

**Copie sur écriture et générations.**
- Chaque écriture d'étendue tire un **nonce neuf** et l'écrit avec le pointeur, dans la même génération.
- Une panne avant la validation laisse l'ancien pointeur, avec son ancien nonce et son ancienne étiquette, intacts : rien n'est rejoué.
- Les blocs libérés gardent un chiffré, illisible sans la clé.
- Les **instantanés** (objet 3, futurs) partagent les étendues, donc la clé. Une rotation de clé devra les compter (§5.5).

**Réécriture partielle.**
- 4 Kio au milieu d'une étendue de 16 blocs coûtent la relecture, le déchiffrement, le rechiffrement et la réécriture des 64 Kio, soit 16 fois l'écriture demandée (déjà chiffré en §5.13).
- Les fichiers réécrits au hasard (`.reseau`, petits) tiennent en une étendue courte ou en données en ligne.

**Quotas.** Tout se compte au domaine, comme aujourd'hui (5.11).
- Les étendues de 72 octets font plus de feuilles d'arbre : un fichier de 1 Gio prend +0,06 %, un fichier de 1 Mio aucun bloc de plus.
- Les données en ligne passent de 3 072 à 3 032 octets : un fichier de 3 033 à 3 072 octets prend un bloc.
- **La réserve d'une écriture** doit se calculer sur l'étendue réécrite, et non sur la seule demande : 16 blocs pour 1 bloc demandé. Sinon, une réécriture au ras du quota passerait la vérification puis échouerait au milieu. La garde (2 × le quota libre) couvre déjà ce pire cas pour les domaines gardés.
- La table des clés (§5.2) compte au domaine 0.

**Taille du moteur.**
- `write.rs` + `commit.rs` sont plafonnés à 2 600 lignes. Ils en font 2 514.
- Le chiffrement va dans un sous-module, `write/chiffre.rs`, et dans `ardoise-format` (étendue de 72 octets, table des clés). Il ne va pas dans le cœur du moteur.

## 4. Intégrité

### 4.1 Construction

- **XChaCha20-Poly1305**, nonce de 24 octets **tiré de l'aléa** à chaque écriture d'étendue, rangé dans le pointeur (décidé, §5.13 ; Onyx §3.1).
- `aead::Nonce` ne naît que du générateur d'Onyx et se consomme. Réutiliser un nonce ne compile pas.
- **Données associées** de l'étendue :
  ```
  « ardoise.extent.v1 » ‖ UUID du volume ‖ id du domaine ‖ version de clé ‖ id de l'objet ‖ bloc logique ‖ longueur
  ```
  Chaque morceau a une longueur fixe. Une étendue déplacée vers un autre volume, domaine, objet ou décalage est refusée.
- **Échec d'ouverture** : le tampon de l'étendue est remis à zéro avant le retour, et l'erreur `Integrity` est rendue au client. Ni panique ni clair partiel. Une lecture qui couvre plusieurs étendues et échoue sur une suivante remet aussi à zéro tout le tampon de destination, par le lecteur comme par l'écrivain (0.21.1, essai `a_read_that_fails_on_a_later_extent_leaves_nothing_in_the_buffer`). Sur le protocole, un refus ne porte jamais de données.
- **Sans aléa**, l'écriture est refusée, jamais faite avec un nonce faible. Onyx refuse déjà ; Ardoise rend `NoEntropy` et le volume reste à sa génération.

### 4.2 Noms

La place des noms chiffrés est réservée (312 octets). **Recommandation :**
- les noms des dossiers chiffrés viennent à l'**étape 2**, avec `home` ;
- ils suivent la construction E d'Onyx (feuille de route §3.2) : hachage à clé de 16 octets pour la recherche, puis XChaCha20-Poly1305 à nonce rangé ;
- elle n'ajoute aucune primitive.

À l'étape 1, les noms de `prive/*` restent en clair. Ce sont des noms fixés par les services (`.reseau`), pas des secrets.

**Livré à l'étape 2 (0.21.0)** : voir §13.

### 4.3 Anti-retour : ce qu'on ne promet pas, et pourquoi

Les pointeurs et les nœuds ne portent qu'une somme CRC32C, non authentifiée
(§5.14). Une somme cryptographique de l'arbre entier coûterait un format
nouveau et environ 75 % de métadonnées en plus. C'est écarté.

Conséquence : un attaquant hors ligne peut **remettre l'ancien pointeur
d'une étendue**, avec son ancien nonce et son ancienne étiquette, tant que
l'ancien chiffré est sur le disque. Il peut aussi **tronquer ou supprimer**
un fichier, ou rendre une image ancienne entière.

- Lier la génération dans les données associées ne change rien : l'ancien pointeur porte sa propre naissance.
- Sceller le seul superbloc ne change rien non plus : une somme CRC se forge, et l'arbre dessous n'est pas lié au sceau.

**Décision proposée.** L'anti-retour hors ligne est **hors champ** jusqu'au
compteur monotone matériel. Un **essai de limite** (§9) le rend visible au
lieu de le taire. Les secrets qui l'exigent ont leur propre anti-retour
(Obsidienne D15).

## 5. La clé

### 5.1 Hiérarchie

```
phrase ──Argon2id(sel, paramètres de l'emplacement)──▶ KEK de l'emplacement
                                                          └─ enveloppe AEAD ─▶ VMK (256 bits aléatoires, propre au volume)
VMK ──HKDF-SHA-512, Domain « ardoise.domain-key.v1 »,
      contexte = UUID ‖ id du domaine ‖ utilisateur ‖ application ‖ version de clé──▶ clé de domaine
clé de domaine ──HKDF-SHA-512, Domain « ardoise.file-key.v1 », contexte = nonce d'objet (16 octets)──▶ sous-clé du fichier
```

- La clé de domaine reste **dérivée, jamais écrite**, comme le veut §5.13. Seule la VMK est écrite, **enveloppée**, au niveau du volume.
- L'enveloppe par domaine reste écartée.
- Toutes les primitives sont dans Onyx 0.16.1 :
  - `password::argon2id` (paramètres bornés : 64 à 256 Mio, t = 3 ou 4, p = 1 à 4) ;
  - `kdf::hkdf_sha512` (domaine obligatoire) ;
  - `aead::seal` et `aead::open` ;
  - `Key32`, effacée à la libération.

### 5.2 Table des clés : objet 4, réservé

- C'est un objet du domaine 0, d'identifiant **4** : les identifiants inférieurs à 16 sont réservés ; 1 est la table des domaines, 2 la racine, 3 les instantanés.
- Elle n'existe que sous le bit incompatible `ENCRYPTION`.
- Elle contient **8 emplacements** de 128 octets, que voici :

| Octets | Champ |
|---|---|
| 0 | genre : 0 vide, 1 phrase, 2 clé de secours (3, TPM, reste à définir : refusé aujourd'hui) |
| 1..4 | réservé, 0 |
| 4..8 | version de la VMK enveloppée |
| 8..20 | Argon2id : m (Kio), t, p, en 32 bits chacun (0 pour la clé de secours) ; **vérifiés par `KdfParams::new` avant tout calcul** (un en-tête forgé ne fait pas allouer 4 Gio) |
| 20..24 | réservé, 0 |
| 24..40 | sel, 16 octets aléatoires |
| 40..64 | nonce de l'enveloppe, 24 octets |
| 64..112 | VMK enveloppée (32) ‖ étiquette (16) |
| 112..128 | réservé, 0 |

Les données associées d'une enveloppe sont :
```
« ardoise.keyslot.v1 » ‖ UUID ‖ indice ‖ octets 0..64 de l'emplacement (genre, version, paramètres, sel, nonce)
```
Un emplacement copié vers une autre place, d'une autre version, ou dont on baisse les paramètres, ne s'ouvre pas.

### 5.3 Saisie de la phrase : au bureau, pas dans Galet (recommandé)

Le volume d'Ardoise n'est **pas nécessaire au démarrage** : le bureau démarre
sans disque, et un `ardoised` en mémoire le sert. Le domaine 0 reste en clair.

- **Où.** Un dialogue de déverrouillage de Jaspe, au bureau, transmet la phrase à `ardoised` par une demande nouvelle, `Unlock`.
- **Qui peut la faire.** Seul le rang désigné dans la table des clients (comme `prive`), jamais un autre.
- **Ce que fait `ardoised`.** Il calcule Argon2id, ouvre la VMK et dérive les clés de domaine. Ce qui est effacé, et prouvé par un essai (0.21.1) :
  - la KEK et les clés : des `Key32` d'Onyx, effacées à leur destruction ;
  - après chaque demande de clés (16 à 21), la demande reçue (la phrase) et la réponse rendue (la clé de secours), dans les tampons de la boucle (`wipe_secrets`, essai `the_buffers_that_carried_a_secret_are_wiped_after_the_reply`) ; la boucle remet aussi à zéro sa page de messages ;
  - le tampon de travail du service, qui porte la clé de secours le temps de l'encoder (essai `the_scratch_that_held_a_recovery_key_is_wiped`) ;
  - (0.21.5) dans le moteur, la clé de secours tirée vit dans un `Key32` d'Onyx jusqu'au retour (activation, rotation) : un retour anticipé sur erreur ne laisse plus de tableau non effacé ;
  - (0.21.5) côté client, les deux tampons d'envoi et de réception de `ardoise_proto::Client`, effacés par les quatre demandes à secret (déverrouiller, activer, changer la phrase, tourner) avant de rendre, sur tous les chemins (succès, refus, réponse mal formée ou tronquée, transport en échec), et à la demande par `Client::wipe_buffers` (essais unitaires du client, motif cherché dans les tampons). Ces tampons sont de taille fixe, jamais réalloués.

  Une seule fonction d'effacement pour Ardoise, `ardoise_proto::wipe` (écritures volatiles puis barrière du compilateur, seul code `unsafe` d'`ardoise-proto`) : Onyx efface ses propres tampons par `zeroize` mais n'en exporte pas de fonction, et `ardoise-proto`, dépendance de `std`, ne peut pas prendre `zeroize`. `ardoise-serve` l'emploie aussi (clé de secours rendue, tampon de travail, `wipe_secrets`) ; il ne dépend plus de `zeroize`.

  **Mémoire d'Argon2id refusée.** Onyx la demande par `try_reserve_exact` et rend une erreur ; le moteur la dit `MemoryLimit`, le service `Limit`. Activer tire tout, Argon2id compris, avant la première écriture ; changer la phrase et tourner calculent avant d'écrire. Essai `argon2id_without_memory_is_refused_cleanly` (allocateur qui refuse les blocs de 32 Mio et plus) : chaque demande à secret refusée par `Limit`, l'état des clés inchangé, le volume en clair toujours servi, l'ancienne phrase ouvre toujours, et la même demande réussit dès que la mémoire revient.

  **Ce qui n'est pas prouvé** : les copies que le compilateur fait en déplaçant une valeur (la clé de secours rendue, de la sortie du moteur jusqu'au tampon de travail ; la phrase dans la pile de l'appelant du client), la mémoire interne d'Argon2id (celle d'Onyx, qu'Onyx efface sans qu'Ardoise le vérifie), les tampons propres au transport du client (son `Link`) et celui du noyau.
- **Avant le déverrouillage.** Une demande vers un domaine chiffré rend `Locked` :
  - `reseau` démarre sans réseau enregistré et le dit ;
  - le bureau marche.
- **À l'arrêt et au verrouillage**, les clés sont effacées (`Key32`) : `Filesystem::lock` remet `keys` à `None`, ce qui détruit le trousseau et chaque `Key32` (effacé par son `Drop`, côté Onyx). Le moteur n'a pas de cache de clair. Depuis la 0.21.6, l'allocateur d'`ardoised` (`WipeOnFree`) efface chaque bloc avant de le rendre, si bien qu'aucun clair passé par le tas (étendues, noms, modifications en attente, phrase) ne reste dans la mémoire libérée.
- **La phrase ne va jamais dans un journal.** Ni `ardoised`, ni le dialogue, ni le protocole ne la formatent. Un essai le prouve sur le journal série (§9).

Ce choix est la question 1 (§11).

Galet, par contraste, exigerait :
- Argon2id (64 Mio au moins) avant le noyau ;
- puis une remise de la clé par Basalte à `ardoised` ;
- donc une clé qui traverse toute la chaîne de démarrage.

Galet ne deviendra utile qu'avec l'écran de connexion (§5.4) ou avec un domaine système chiffré : ni l'un ni l'autre n'est demandé.

### 5.4 Utilisateurs, TPM, plusieurs emplacements

- **Aujourd'hui** (aucun utilisateur), les domaines portent l'utilisateur de la machine, et la VMK tient lieu de clé d'utilisateur.
- **Avec `accountd`** :
  - la clé d'un domaine d'utilisateur se dérivera de la clé maîtresse de cet utilisateur (UMK, comme Obsidienne D9) ;
  - la connexion remplacera le dialogue ;
  - le passage d'une clé à l'autre est une **version de clé** de plus pour ces domaines (§6).
- **TPM** : genre d'emplacement 3, réservé, rien avant le démarrage mesuré par Galet.
- **Changer de phrase** se fait en **deux générations** (0.22.0) : la première pose l'emplacement neuf, vérifié par une ouverture, à la place de l'ancien ; puis l'ancien bloc de la table est mis à zéro et une seconde génération remplace le superbloc d'avant (§5.5). Une coupure laisse l'ancienne phrase ou la nouvelle, jamais aucune, jamais les deux une fois la réussite annoncée.
- **Limite** : jusqu'à la 0.21.8, l'ancien bloc de la table survivait, libre, sur le support, et le superbloc de la génération d'avant le désignait encore : l'ancienne phrase rouvrait le volume à qui remettait ce superbloc en tête. Depuis la 0.22.0 (constat A6), l'ancien bloc est mis à zéro et le superbloc d'avant remplacé (§5.5, « ce que cela garantit »). Une phrase **compromise** demande toujours une **rotation de la VMK** (§5.5), pas un simple changement : qui a eu la phrase a pu garder la clé maîtresse.
- **Plusieurs emplacements** : 8. Plus de 8 est refusé.
- **Retirer le dernier emplacement** est refusé, sauf effacement voulu du volume.

### 5.5 Rotation (livrée en 0.19.0)

- Une VMK neuve et la version de clé + 1 se posent par domaine.
- Chaque fichier chiffré est relu sous l'ancienne clé et réécrit sous la nouvelle, **dans la même génération** que la table neuve : une coupure laisse tout l'ancien ou tout le neuf. Ce qui ne tient pas en une génération (borne des modifications en attente) est refusé sans rien changer (`PendingLimit`) ; un passage par morceaux viendra avec de grands dossiers privés.
- La rotation rend une **clé de secours neuve** : l'ancienne n'ouvre plus rien.
- Les instantanés (futurs) qui citeraient l'ancienne version devront garder l'ancienne clé dérivable tant qu'ils vivent.

**Ce que la rotation et le changement de phrase effacent, et ce qu'ils ne garantissent pas (0.22.0, constats A6 et A7 de l'audit du 2026-12-24).**

Le fait, rejoué par un essai : après une rotation, l'ancienne table des clés et tous les anciens chiffrés restaient sur le disque, dans des blocs libres mais intacts, et l'un des deux superblocs — celui de la génération d'avant — les désignait encore. Qui écrit le disque éteint n'avait qu'à abîmer le superbloc neuf : le montage reprenait l'ancien, et **l'ancienne phrase ouvrait tout ce qui existait avant la rotation**. Pareil après un changement de phrase.

Ce qui est fait maintenant, dans l'ordre, après la validation de la rotation (ou du changement de phrase) :

1. le bloc de l'**ancienne table des clés** est réécrit de zéros, et le périphérique vidé (`flush`) : c'est lui qui rend l'ancien secret utile, il part le premier ;
2. chaque autre bloc que cette validation a libéré — les anciens chiffrés, les anciens nœuds — est réécrit de zéros, puis le périphérique est vidé ;
3. une **génération de plus** est validée, qui remplace le superbloc d'avant (primaire et miroir) : plus aucun superbloc ne désigne l'état d'avant. Elle ne récrit **que** les superblocs : récrire aussi la table des clés en laisserait une seconde copie dans un bloc libre, que l'opération suivante n'effacerait pas (seconde relecture, N1).

Avant l'étape 1, la génération neuve est sûre (vidage confirmé) et son superbloc est relu et comparé : rien n'est effacé sur la foi d'un superbloc que le disque ne rend pas.

**Ce que répond l'opération** (relecture de la 0.22.0, M1). `Erased` n'est annoncé que si l'ancien secret n'ouvre plus rien sur le périphérique. Les issues, dites au client **et** au journal du service :

| Issue | Réponse au client | Ligne du journal (`ardoised: …`) | Ce qui est vrai sur le disque |
|---|---|---|---|
| **Faite, ancien secret effacé** | réussite, `Old::Erased` ; clé de secours neuve (rotation) | aucune | les étapes 1 et 2 sont écrites et vidées : l'ancienne table n'est plus sur aucun bloc logique. Si l'étape 3 a été refusée, le superbloc d'avant ne désigne plus que des zéros, et le moteur passe en lecture seule. |
| **Faite, ancien secret non effacé** | réussite, `Old::Left` ; clé de secours neuve, **valable** | `key change done, old secret not erased from the disk, retried at next start` | la génération neuve est celle que le montage suivant prendra (son primaire et son miroir sont écrits et vidés), mais le périphérique a refusé l'effacement : l'ancienne table est peut-être encore sur le disque. Le moteur est en lecture seule. **L'effacement est repris au montage suivant.** |
| **Issue incertaine** | changement de phrase : échec `Unsettled` (25) ; rotation : `Old::Unsettled` **avec la clé de secours neuve** | `key change unsettled, the disk did not confirm: old or new secret at next start` | le périphérique a refusé une écriture ou un vidage à un moment où l'on ne peut plus savoir laquelle des deux générations le montage suivant prendra. Le moteur est en lecture seule ; au démarrage suivant le volume s'ouvre avec **un seul** des deux secrets. Il faut garder l'ancien et le nouveau, essayer le nouveau d'abord, puis refaire l'opération. |
| **Faite, ancien secret effacé, service en lecture seule** | réussite, `Old::Erased` | `key change done, but the disk refused a write: read-only until the next start` | comme la première ligne, mais le périphérique a refusé une écriture en route (miroir récrit ensuite, ou étape 3) : le moteur n'écrit plus jusqu'au redémarrage. |
| **Non faite** | l'échec du périphérique (`Io`) | `key change not done, the disk refused: the old secret still opens` | rien n'a changé : relu, le superbloc neuf n'est pas posé. Les anciens secrets valent toujours. |

Une clé de secours est rendue dès que la génération neuve **peut** être celle du démarrage suivant : confirmée, elle ouvre ; incertaine (`Old::Unsettled`), elle ouvre si c'est la phrase neuve qui ouvre, l'ancienne sinon — garder les quatre jusqu'au redémarrage. La taire la perdrait pour toujours (troisième relecture, P1). Un mauvais secret ou un manque de place ne sont pas écrits au journal : le client les apprend seul.

**Reprise au montage.** À chaque montage en écriture d'un volume chiffré, les autres copies de superbloc, de génération plus basse, sont relues. Si l'une désigne une **autre** table des clés que la génération montée, dans un bloc que celle-ci laisse libre : l'autre copie du superbloc monté est récrite et le périphérique vidé (après un redémarrage à chaud, la génération neuve peut n'être que dans le cache du disque ; effacer d'abord laisserait, courant coupé, un volume qu'aucun secret n'ouvre : seconde relecture, N2), puis l'ancienne table est mise à zéro, le périphérique vidé, et une génération de plus remplace la copie. Le service l'écrit à son journal : `an old key table was left on the disk, erased now`, ou `an old key table may be left on the disk, not read or not erased`. Dans ce second cas — dit aussi quand la table montée elle-même est abîmée, ce qui ferme le volume au déverrouillage —, si le périphérique a refusé une **écriture**, le service s'arrête sur `volume mounted read-only` : un périphérique qui refuse d'écrire n'est pas servi. S'il n'a refusé qu'une **lecture** sur le chemin de l'ancienne table, on ne sait pas s'il en reste une : le volume est servi, et les validations suivantes peuvent remplacer le superbloc qui la désignait ; le remède sûr est une rotation, ou le reformatage. Une ancienne table au bloc connu mais illisible est mise à zéro sans être lue. Les anciens **chiffrés** d'une opération interrompue ne sont pas effacés par cette reprise : sans l'ancienne table, plus aucun secret ne les ouvre, mais ils restent dans des blocs libres jusqu'à leur réemploi.

Ce que cela garantit, sur un périphérique qui écrit là où on lui dit (disque à plateaux, image en fichier, les blocs **logiques** de tout support) : après une réussite annoncée `Erased`, relire tous les blocs du volume ne rend plus l'ancienne table des clés ; l'ancienne phrase et l'ancienne clé de secours n'ouvrent plus rien, quel que soit le superbloc qu'on abîme. Les essais refusent tour à tour **chaque** écriture et **chaque** vidage de la séquence, une fois puis pour de bon, et coupent à chaque point : le volume s'ouvre toujours avec exactement un secret, jamais l'ancien après une réussite `Erased`, et la clé de secours rendue ouvre toujours (`crates/ardoise-core/tests/rotation.rs`, `crates/ardoise-serve/tests/cles.rs`).

Ce que cela **ne garantit pas** :

- **Sur un SSD ou toute mémoire flash** (c'est le cas de la machine d'essai, NVMe) : écrire des zéros à une adresse logique ne détruit pas les cellules qui portaient l'ancien contenu. Le contrôleur écrit ailleurs et garde l'ancienne page jusqu'à son ramasse-miettes, parfois longtemps, parfois dans des blocs de réserve ou retirés du service que rien ne réécrira jamais. Ces copies ne se lisent pas par l'interface normale du disque ; elles se lisent en dessoudant les puces ou par les commandes de diagnostic du fabricant. **Contre cet attaquant-là, la rotation ne révoque rien** : avec l'ancienne phrase et une ancienne page de la table des clés, il a l'ancienne clé maîtresse et tout ce qui était scellé sous elle et dont une copie subsiste. Ardoise n'envoie ni `TRIM` ni effacement sécurisé ; même envoyés, ils ne sont que des demandes.
- **Ce qui a été libéré avant** : les blocs libérés par des validations antérieures (un fichier supprimé il y a un mois) ne sont pas effacés, ni par la rotation ni autrement. Ils sont chiffrés sous une clé que la rotation remplace, mais l'ancienne table qui la donnait n'est effacée que depuis cette version : **un volume qui a tourné sa clé avec une version d'avant la 0.22.0 garde peut-être une ancienne table dans un bloc libre** ; rien ne la désigne plus, elle se trouve en balayant le disque. Le remède sûr est de reformater.
- **Un disque hostile peut cacher l'ancienne table à la reprise** (limite du 2026-12-25) : il lui suffit de rendre indéchiffrable le superbloc qui la désignait. La reprise ne trouve alors rien et ne dénonce rien. Il n'y gagne pas : il pouvait déjà garder une copie de cette table.
- **Une opération de clés interrompue avant ses superblocs** par une coupure, refusée à l'écriture du premier superbloc, ou sur un disque qui n'écrit plus (un échec plus tôt, place comprise, met cette table à zéro si le disque écrit encore) peut laisser dans un bloc libre la table **neuve** qu'elle préparait. Rien ne la désigne et aucune reprise ne la cherche ; elle porte la clé maîtresse sous la phrase qu'on voulait poser. Souvent la tentative suivante réemploie le bloc ; ce n'est pas garanti. Qui balaie le disque et connaît cette phrase ouvre alors le volume, même si elle a été changée depuis ; une rotation menée au bout rend cette table inutile pour ce qui s'écrit ensuite.
- **Une copie du disque faite avant** la rotation reste ouverte par l'ancienne phrase : rien ne peut y remédier.
- **Un périphérique qui ment** : un disque qui confirme un vidage sans l'avoir fait rend fausses toutes ces réponses ; Ardoise ne peut que croire ses confirmations.
- **Entre les deux générations** : après la validation de la rotation et avant l'effacement, une coupure laisse un volume ouvert par les secrets neufs, dont l'ancien superbloc désigne encore l'ancienne table. Aucune réussite n'a été annoncée à ce moment-là (le client n'a rien reçu) ; l'effacement est repris au montage suivant, qui le dit au journal. Tant que ce montage n'a pas eu lieu, l'ancienne phrase rouvre l'ancien état à qui abîme le superbloc neuf.

En une phrase, pour l'utilisateur : **changer de phrase ou tourner la clé protège d'une phrase devinée ou vue, pas de quelqu'un qui a déjà eu le disque entre les mains avec l'ancienne phrase, ni d'un laboratoire sur un SSD ; pour cela, il faut détruire ou reformater le support.**

**Rotation qui échoue tard (A7).** Avant la 0.22.0, un périphérique qui refusait une écriture **après** le superbloc neuf laissait la rotation faite sur le disque et une erreur au client, sans la clé de secours neuve. Le moteur relit désormais le superbloc primaire après l'échec. Si ni lui ni son miroir n'est posé, rien n'a changé (« non faite »). S'il l'est, **identique à celui qui a été écrit**, le moteur réécrit le miroir et vide le périphérique : confirmé, la génération neuve est celle du montage suivant, la clé de secours neuve est rendue, et l'effacement est tenté (« faite », effacée ou non) ; non confirmé, le primaire illisible ou différent, ou le miroir portant seul la génération neuve (le montage la prendrait), l'issue est **incertaine**. Dans tous ces cas le moteur reste en lecture seule jusqu'au redémarrage.

## 6. Migration d'un volume 0.18 en clair

> **Décidé le 2026-12-22 (§11, question 3) : la partition d'essai est
> reformatée en volume chiffré neuf.** Aucune conversion sur place n'est
> écrite ; ce qui suit reste pour mémoire. L'activation remet à zéro
> chaque bloc de la partition avant de construire le volume neuf (§12).

1. Un volume 0.18 lu par l'écrivain suivant reste tel quel tant qu'on ne demande rien.
2. **Créer la phrase** :
   - pose le bit `ENCRYPTION` ;
   - crée la table des clés ;
   - marque les domaines `prive/*` comme chiffrés ;
   - le tout dans une génération.

   **À partir de là, un `ardoised` 0.18 refuse le volume** (`Unsupported`). L'assemblage doit donc livrer le nouvel `ardoised` avant.
3. **Passage de copie**, fichier par fichier :
   - chaque fichier est relu en clair, réécrit chiffré, puis validé ;
   - le drapeau `ENCRYPTED` est **par objet**, et un domaine en cours de passage mêle donc légitimement les deux ;
   - une coupure laisse chaque fichier soit ancien et en clair, soit neuf et chiffré.
4. **Rémanence.** Les blocs libérés gardent l'**ancien clair** jusqu'à leur réemploi, et un SSD peut en garder des copies remappées. Un `discard` des blocs libérés est fait au mieux, sans rien garantir.
   - **Une phrase Wi-Fi écrite en clair avant la migration doit être tenue pour exposée** à qui a lu le disque avant ou lit les blocs libres après.
   - Pour la partition d'essai, **reformater** (volume neuf, chiffré dès sa naissance) est plus sûr et plus simple. C'est la question 3 (§11).

## 7. Ce qui reste en clair

**Sur le volume :**
- le superbloc ;
- la carte d'espace ;
- la table des objets ;
- la **table des domaines** : limites, usages, utilisateur, application, genre, algorithme, compte d'objets ;
- la table des clés, sans rien de secret : sels, paramètres, enveloppes ;
- tout le domaine 0 ;
- à l'étape 1, les **noms** de `prive/*` et toute la **forme** : arborescence, nombre d'entrées, tailles, dates, genres, nombre et longueur des étendues ;
- depuis l'étape 2 (§13), les noms des dossiers chiffrés ne sont plus en clair, mais la **forme** l'est toujours, avec la longueur approchée de chaque nom.

**Hors d'Ardoise, toujours en clair :**
- l'image de démarrage sur l'ESP, y compris l'entrée `reseau-wifi` d'une clé construite avec `SILEX_WIFI_RESEAU`. Ardoise n'y peut rien. **Proposé** : retirer cette option de construction dès que l'étape 1 est livrée ;
- le journal ;
- la partition ext4, en lecture seule.

## 8. Coût

**Estimations, non mesurées.** Aucun banc d'essai n'existe dans Onyx ni dans Ardoise.

| Poste | Estimation | Pourquoi |
|---|---|---|
| XChaCha20-Poly1305 portable (`*_backend="soft"`, **sans AES-NI ni SIMD exigés**) | ≈ 4 à 6 cycles/octet, soit **≈ 0,5 à 0,8 Go/s par cœur** à 3 à 4 GHz ; 10 à 50 × moins sous QEMU sans KVM | ChaCha20 portable 64 bits plus Poly1305 portable ; ordre de grandeur courant pour ces implantations |
| Effacement de pile d'Onyx | 48 Kio réécrits par opération (≈ 2 à 5 µs) : ≈ 3 % sur une étendue de 64 Kio, **≈ 50 % et plus sur une étendue de 4 Kio** | `scrub_stack`, mesuré par Onyx en taille, pas en temps |
| Tirage d'aléa | 1 par étendue écrite (32 octets de la source, réensemencement) | Onyx §3.1 |
| Sous-clé de fichier | 1 HKDF-SHA-512 par ouverture de fichier | négligeable devant une E/S |
| Déverrouillage | Argon2id à 64 Mio, t = 3 : ≈ 0,2 à 0,6 s sur matériel réel, plusieurs secondes sans KVM ; **64 Mio de mémoire en plus pour `ardoised`** pendant ce temps | plancher d'Onyx |
| Place | +40 octets par étendue ; +40 octets de données en ligne ; 1 bloc pour la table des clés | §3 |

Le disque NVMe va plus vite que ce débit : un gros fichier séquentiel sera
**borné par le processeur**. Pour `prive/*` (des fichiers de quelques Kio),
le coût est dominé par l'effacement de pile et par la réécriture d'étendue.

**Prérequis :**
- **Onyx** (version mineure) : `seal_detached` / `open_detached` sur place, sans allocation, avec remise à zéro sur échec, déjà prévus (feuille de route §3.1) ; puis un **banc de mesure** (hôte, QEMU avec et sans KVM), dont le seuil d'acceptation est à fixer avant le code.
- **Silex** : une `EntropySource` pour `ardoised`. Aujourd'hui la seule source est l'instruction `rdrand` exposée par Basalte, sans service d'entropie. Onyx ne voit qu'une panne franche de la source.

## 9. Essais qui prouveront chaque propriété

| Propriété | Essai |
|---|---|
| Confidentialité | écrire un témoin aléatoire de 32 octets dans `prive/x`, démonter, chercher le témoin (et ses 16 premiers octets) dans l'image brute : **absent** ; le même dans un domaine en clair : **présent** (témoin) ; la phrase absente de l'image |
| Phrase jamais journalisée | scénario Silex `chiffre` : les deux phrases cherchées dans le journal série et dans l'image du disque : absentes. Cela couvre les chemins de ce scénario, pas toute voie de journalisation possible |
| Authenticité | **fait (0.21.1)** : chaque bit du chiffré, du nonce et de l'étiquette d'une étendue retourné un à un (`every_flipped_bit_of_a_sealed_extent_is_refused`, un sur 97 sous Miri) : `Integrity`, tampon nul, aucune panique ; une étiquette fausse sous des sommes justes, sur une lecture de plusieurs étendues, refusée sans clair partiel. Sur disque, un octet changé est vu d'abord par la somme CRC (`Corrupted`), avant l'AEAD ; cible `ardoise-fuzz` `sealed` |
| Pas de transplantation | échanger deux pointeurs d'étendue entre objets, décalages, domaines, et entre deux volumes de même phrase : refusé |
| Nonces uniques | **fait** : 300 réécritures validées de la même étendue, puis l'image de la 101ᵉ génération remontée et réécrite : tous les nonces distincts (`every_rewrite_draws_a_fresh_nonce`) ; source d'aléa qui refuse : `NoEntropy`, image identique à l'octet, y compris une panne à n'importe quel tirage du reformatage chiffré (`a_reformat_whose_randomness_fails_at_any_draw_changes_nothing`) |
| Emplacements | mauvaise phrase refusée ; paramètres hors bornes dans l'en-tête refusés **avant** calcul ; emplacement copié vers un autre indice refusé ; 9ᵉ emplacement refusé ; dernier emplacement non retirable |
| Changement de phrase sous coupure | `ardoise-sim` coupe à chaque écriture ; sur chaque état, la clé de secours de sa génération ouvre le volume ; la phrase (Argon2id, coûteuse) n'est essayée qu'une fois par génération rencontrée, non sur chaque état |
| Verrouillé | avant `Unlock` : `Locked` pour un domaine chiffré, domaine 0 servi ; `check` sans clé valide le volume ; suppression sans clé : quota rendu |
| Quotas | usage exact au bloc avec étendues de 72 octets et données en ligne de 3 032 ; réécriture partielle au ras du quota refusée **avant** toute écriture |
| Compatibilité | un lecteur 0.18 refuse un volume `ENCRYPTION` (`Unsupported`) ; un volume 0.18 relu et réécrit sans chiffrement reste lisible par 0.18 |
| Activation, changement de phrase, rotation sous coupure | `ardoise-sim` : chaque état d'une coupure est sain, d'une génération validée, ouvert par la clé de cette génération et non par une autre (la migration sur place n'est pas écrite : §6). L'activation logique (`activate`) seulement ; le **reformatage chiffré** que fait le service a sa propre garantie, plus faible (§12, essai `power_cuts_during_the_reformat_leave_the_old_volume_a_blank_or_the_new_one`) |
| Limite anti-retour | **fait en partie** : une image ancienne entière remise en place se monte et se lit (`rollback_to_an_old_image_is_accepted`, `limits_shape_sizes_and_dates_stay_visible_and_rollback_is_accepted`). Le rejeu d'un **seul** ancien pointeur d'étendue dans un volume récent n'est pas essayé : il demande de forger les sommes de l'arbre au-dessus, et il est accepté par construction (les données associées ne lient pas la génération, §4.3) |
| Bout en bout (Silex) | QEMU, avec KVM et sans : créer la phrase, enregistrer un réseau (scénario `reseau`), redémarrer, déverrouiller, réseau retrouvé ; sans déverrouillage, `reseau` dit « verrouillé » et le bureau marche |
| Absence de défaut mémoire | Miri sur `ardoise-format` (étendue chiffrée, table des clés) et sur le chemin de lecture ; vecteurs Wycheproof XChaCha20-Poly1305 rejoués sur l'interface détachée (côté Onyx) |

## 10. Découpage proposé (pour mémoire, sans engagement de version)

1. **Onyx** : interface détachée, puis banc de mesure.
2. **Ardoise** :
   - format (étendue de 72 octets, objet 4, lecture refusée sans clé) ;
   - puis l'écrivain (`write/cles.rs`) ;
   - puis `Unlock`/`Locked` dans le protocole ;
   - puis la migration.
3. **Silex** :
   - `EntropySource` ;
   - dialogue de Jaspe ;
   - droits du manifeste (seul le dialogue appelle `Unlock`) ;
   - scénario de bout en bout ;
   - retrait de `SILEX_WIFI_RESEAU`.
4. **Étape 2** : `home`, puis les noms chiffrés.

## 11. Décisions de l'utilisateur (2026-12-22)

**Variante B retenue.**

1. **La phrase se saisit au bureau**, après le démarrage, par un dialogue de Jaspe qui l'envoie à `ardoised` (`Unlock`) ; réseaux enregistrés et dossiers privés restent indisponibles jusque-là.
2. **Oui, une clé de secours** est créée à l'activation : 256 bits aléatoires, montrés une fois, dans un emplacement de genre 2.
3. **La partition d'essai est reformatée** en volume chiffré neuf : pas de conversion sur place à écrire.

Les questions telles qu'elles étaient posées :

1. **Où saisir la phrase.** Au bureau après le démarrage (recommandé), en acceptant que les réseaux Wi-Fi enregistrés et les dossiers privés restent indisponibles jusqu'au déverrouillage ? Ou dans Galet, avant le noyau, au prix d'une clé qui traverse la chaîne de démarrage ?
2. **Une clé de récupération ?** Une clé aléatoire de 256 bits, montrée une fois, dans l'emplacement de genre 2. Sans elle, **une phrase oubliée rend les domaines chiffrés irrécupérables**. Avec elle, il y a un second secret à garder hors de la machine.
3. **Migration de `silex-essai`.** Reformater la partition en volume chiffré neuf (recommandé : rien de clair ne survit, les réseaux sont à ressaisir) ? Ou convertir en place, avec l'ancien clair qui reste dans les blocs libres (§6) ?

## 12. Ce que livre l'étape 1 (Ardoise 0.19.0)

- **Format** : bit incompatible 0 (`ENCRYPTION`) ; drapeau `ENCRYPTED` et nonce d'objet de 16 octets (nœud, octets 80..96) ; étendue scellée de 72 octets (drapeau 1) ; données en ligne scellées (3 032 octets au plus, sceau de 40 octets à la suite) ; 42 étendues scellées par nœud, 56 par feuille ; algorithme (octet 33) et version de clé (36..40) dans l'enregistrement de domaine, le domaine 0 jamais chiffré ; objet 4, table des clés (§5.2).
- **Moteur** (`crypt.rs`, `cles.rs`, `write/cles.rs`) : tout scellement se fait avant la première écriture d'une validation ; sans aléa, `NoEntropy`, image identique et volume toujours inscriptible ; verrouillé, un fichier chiffré se liste, se supprime (quota rendu) mais ne se lit ni ne s'écrit (`Locked`), **avant toute lecture au-delà de son nœud** ; un fichier chiffré ne change pas de domaine (`CrossDomain`) ; activation, changement de phrase et rotation valident aussitôt, en une génération, et exigent qu'il n'y ait rien en attente.
- **Activer reformate** (`reformat_encrypted`), en trois temps depuis 0.21.1, précédés depuis la 0.22.0 d'une marque :
  1. **tout l'aléa d'abord**, Argon2id compris : UUID, clé maîtresse, clé de secours, enveloppes. Sans aléa à n'importe lequel de ces tirages, `NoEntropy`, image identique à l'octet, volume toujours inscriptible (essai `a_reformat_whose_randomness_fails_at_any_draw_changes_nothing`, rouge avant : l'aléa des clés se tirait après l'effacement) ;
  2. la **marque d'effacement en cours** écrite au bloc 0 et vidée (`ARDOISE\x01`, `ardoise_format::ERASING` ; 0.22.0, relecture, M4) : c'est le point de non-retour. Tant qu'elle y est, la partition n'est plus un volume, quoi que portent ses autres blocs, et `claim` la reformate au démarrage suivant — après avoir effacé les superblocs que l'ancien volume y aurait encore (la construction n'écrit que deux des quatre places ; un superbloc ancien aux deux autres, de génération plus haute, ferait monter l'ancien volume à la place du neuf) ;
  3. les autres superblocs effacés **un à un, du plus ancien au plus récent, chacun vidé** — aux places de la partition **et** à celles du volume, s'il est plus petit qu'elle —, puis chaque bloc du périphérique, le bloc 0 excepté, remis à zéro et vidé ;
  4. le volume neuf construit (ses superblocs vidés après l'arbre, le primaire avant le miroir), la marque du bloc 0 ôtée en dernier, puis le volume activé.

  Sans la marque, une coupure après l'effacement des superblocs laissait une partition sans volume mais pas sans trace d'Ardoise — le miroir d'un volume plus petit que sa partition (agrandie après coup), ou une image de volume rangée dans un fichier — que `examine` disait abîmée, et refusait pour toujours (essais `an_activation_cut_anywhere_…` d'`ardoise-disk` : coupure après chaque secteur de chaque écriture, sur trois images).

  **Garantie sous coupure** (essai `ardoise-sim` à chaque événement, sous tous les sorts des écritures non vidées, avec la décision de `claim` au redémarrage) : l'état est toujours l'un de ces quatre, et l'état des clés que le service annonce est le vrai :
  - l'ancien volume en clair, **à sa dernière génération** (coupure avant que la marque soit sur le disque ; ou, pour un outil qui monterait l'image sans regarder la marque, avant l'effacement du dernier superbloc) ;
  - une partition marquée, vierge, ou au formatage inachevé, que le service reformate en clair (`Clear`) — y compris, depuis la 0.22.0, quand le volume neuf est construit mais que la marque n'est pas encore ôtée ;
  - le volume neuf, en clair et vide (coupure entre sa construction et la validation de l'activation : `Clear`) ;
  - le volume neuf chiffré, que la phrase et la clé de secours ouvrent.

  Et le démarrage suivant sert la partition dans chacun (0.21.3, essai `after_a_cut_at_any_activation_step_the_next_boot_serves_the_partition` d'`ardoise-serve`, qui coupe après chaque étape puis refait `claim`, le serveur et l'admission) : les deux derniers états n'ont pas encore `home` ; l'admission le fait sur le volume en clair, et sur le volume chiffré, verrouillé, elle admet le client des clés sans `home`, puis se refait après le déverrouillage, qui fait `home` chiffré et applique les quotas. Avant 0.21.3, l'admission refusait ces volumes, pour toujours. Le volume neuf porte `system/version` en clair dès sa construction.
  Sur un volume chiffré, rien d'un client ne se fait en clair (0.21.4, après une relecture de la 0.21.3, jamais publiée, et une reproduction sous QEMU) : un client n'a de droit sur des données qu'une fois ses dossiers vérifiés dans leur compte chiffré ; sans clé ou sans aléa, aucun dossier de client n'est fait (`can_seal`), et le compte dit `Locked` (attendu) ou `NoEntropy` (refusé) ; l'activation ne fait plus `home` elle-même ; le déverrouillage n'est répondu qu'après la réadmission. Essai `no_client_byte_is_ever_written_in_clear_whatever_the_cut` : une coupure après chacun des 13 vidages de l'activation et de la réadmission (12 avant la marque d'effacement de la 0.22.0), démarrage avec et sans aléa, un motif par chemin de chaque client cherché dans l'image brute. Restent en clair, par conception : la racine, `system/` et `prive` (les noms des clients de la table). Sur un volume chiffré, un compte n'est vérifié que si ses dossiers sont scellés dans un domaine chiffré : un `home` resté en clair (volume d'avant 0.21.0, image activée sur un arbre déjà là) est refusé, et le volume est à reformater. Lisible sans la clé, vérifié par l'essai `what_stays_readable_without_the_key` : la table des domaines (usage et limites de chaque client) et, de chaque objet, sa taille, ses dates, son parent et son domaine.

  Ce n'est **pas** la garantie « ancienne ou nouvelle génération » des autres opérations : passé l'effacement, l'ancien contenu est perdu, et l'activation est à refaire (le client n'a jamais reçu de réponse). Coupé après la validation mais avant la réponse, le volume est chiffré et la clé de secours n'a pas été montrée : seule la phrase l'ouvre, à changer ou à tourner (ce qui rend une clé de secours neuve).

  L'essai a trouvé deux défauts, corrigés en 0.21.1 : l'effacement des superblocs en un seul lot laissait remonter l'ancien volume à une **génération plus ancienne** (son miroir) ; la construction écrivait ses superblocs sans vider l'arbre d'abord, et une coupure laissait une partition refusée pour toujours comme abîmée (le même défaut touchait le formatage d'une partition vierge par `claim`).

  Les étapes se suivent par un observateur (0.21.2, `reformat_encrypted_watched`) : `alea`, `superblocs`, `blocs`, `construit`, `active`, chacune vidée avant d'être annoncée ; `ardoised` journalise chacune, et une construction d'essai (`essai-coupure`) s'arrête après celle qu'on lui nomme, pour qu'un scénario de l'assemblage coupe exactement entre deux étapes (README, « Activation, étape par étape »).

  Une mémoire flash peut garder des copies anciennes hors d'atteinte de l'hôte.
- **Seuls les dossiers privés des clients `prive`** (genre Config) sont chiffrés. Le dossier privé d'un client `partage` (le bureau) est dans le compte commun de `home`, en clair : étape 2.
- **Protocole** : demandes 16 à 21 (`KeyState`, `Activate`, `Unlock`, `ChangePassphrase`, `Rotate`, `Lock`), réservées au client des clés de la table (`+cles`, un seul), jamais à une poignée dérivée ; statuts `Locked` (21), `BadSecret` (22), `NoEntropy` (23), `Integrity` (24). Les secrets voyagent dans `Hidden`, dont le `Debug` ne montre rien. La clé de secours se lit en 16 groupes de 4 chiffres hexadécimaux.
- **`ardoised`** (avec `partition`) : aléa de `rdrand` par Basalte, filtré (mot nul, plein ou répété refusé), mêlé à chaque tirage par le générateur d'Onyx ; sans lui, rien de chiffré ne s'écrit et le journal le dit. Tas de 96 Mio (Argon2id), quota du manifeste à 104 Mio. Après une activation, l'admission se refait avant la demande suivante.
- **Outil de l'hôte** : `ardoise mkfs --chiffre` (phrase sur l'entrée standard, clé de secours sur la sortie), `ardoise cat … --phrase | --secours`.
- **Ce qui manque** : un service d'entropie du noyau (une seule source, l'instruction du processeur) ; la rotation par morceaux ; les noms et `home` (étape 2) ; un essai sur matériel réel.

## 13. Ce que livre l'étape 2 (Ardoise 0.21.0)

### 13.1 `home` chiffré

Sur un volume chiffré, **chaque compte est créé chiffré**, y compris le
compte commun de `home` (genre User), où vivent `home` et les dossiers
privés des clients `partage` (le bureau). Verrouillé, `home` ne montre
plus rien : ni noms, ni contenus ; ni créer, ni retirer, ni renommer
(`Locked`).

### 13.2 Noms chiffrés (construction E d'Onyx)

Un dossier qui porte le drapeau `ENCRYPTED` et un nonce d'objet non nul a
des **noms scellés**. Tout dossier créé dans un domaine chiffré en reçoit
un. Un nom stocké :

| Octets | Contenu |
|---|---|
| 16 | hachage à clé du nom clair (HKDF-SHA-512, « ardoise.name-hash.v1 ») |
| 24 | nonce, tiré de l'aléa à chaque scellement |
| 32 à 256 | nom clair, bourré de zéros au multiple de 32 |
| 16 | étiquette XChaCha20-Poly1305 |

Soit 88 à 312 octets, par pas de 32 (la place réservée en 0.19.0).

- **Clé** : une par dossier, HKDF-SHA-512 (« ardoise.names-key.v1 ») de la
  clé du domaine, salée par l'UUID du volume, liée au nonce du dossier.
- **Données associées** : UUID, domaine, dossier, objet désigné, genre et
  hachage. Un nom copié vers une autre entrée, un autre dossier ou un
  autre volume est refusé (`Integrity`), sans panique ; un bourrage non
  minimal ou un hachage qui ne correspond pas au nom ouvert aussi.
- **Aucune primitive nouvelle** : HKDF et l'AEAD d'Onyx déjà employés.

**Déverrouillé, rien ne change pour un client** :
- chercher un nom : une descente vers son hachage, puis l'ouverture des
  quelques entrées de même hachage ;
- lister : les noms viennent dans l'**ordre des hachages** (stable tant que
  la clé ne tourne pas), et un parcours se reprend par le dernier nom
  clair rendu ; un nom retiré entre deux pages reprend après son hachage ;
- **trier** (par nom, taille, date) revient au client, comme la
  **recherche par nom**, qui filtre une liste déjà ouverte ;
- le client du protocole n'exige plus que les noms croissent, seulement
  qu'un nom rendu ne soit ni vide ni celui donné.

**Verrouillé, aucun nom n'est rendu** : lister, chercher, créer, retirer et
renommer dans un dossier aux noms chiffrés rendent `Locked`, avant toute
lecture des noms. `check` vérifie sans clé la forme de chaque nom stocké,
leur ordre et leur nombre.

**Déplacements** : un dossier vide qui entre dans un domaine chiffré reçoit
un nonce ; un dossier vide qui en sort le perd ; un dossier non vide aux
noms scellés ne sort pas vers un domaine en clair (`CrossDomain`) ; un
dossier non vide en clair qui entre garde ses noms clairs (rien n'est
réécrit en route).

**Rotation** : les noms de chaque dossier scellé sont ouverts sous
l'ancienne clé et rescellés sous la neuve, dans la même génération que le
contenu.

### 13.3 Ce qui reste visible sans clé

- la **forme** : arborescence, genres, nombre d'entrées de chaque dossier ;
- les **tailles exactes** des fichiers, et le nombre et la longueur des
  étendues ;
- la **longueur approchée de chaque nom** : sa tranche de 32 octets
  (1 à 32, 33 à 64… 225 à 255) ;
- les **dates** de création et de modification, **en clair**, choisi pour
  quatre raisons :
  1. l'en-tête du nœud n'est pas authentifié (§4.3) : chiffrer les dates
     sans les lier ne protégerait que leur lecture, pas leur valeur ;
  2. les sceller demanderait un nouveau format de nœud, alors que les
     tailles, plus parlantes, restent visibles ;
  3. `check` et la reprise des volumes d'avant les dates les lisent sans
     clé ;
  4. un attaquant qui lit le disque deux fois voit de toute façon quels
     blocs ont changé.
- l'usage de chaque domaine (octets, objets) dans la table des domaines ;
- l'**égalité de deux noms dans un même dossier, au fil du temps** : le
  hachage de recherche est déterministe sous la clé du dossier. Deux
  images du même dossier (deux sauvegardes, deux générations) montrent le
  même hachage pour le même nom, même rescellé sous un nonce neuf : qui
  les compare voit qu'un nom est resté, ou qu'il est revenu. Le chiffré
  du nom, lui, change à chaque scellement. Seule l'égalité **entre
  dossiers** (clés distinctes) et entre volumes n'est pas visible.
  L'essai `a_sealed_name_shows_only_its_length_bucket` affirme le hachage
  stable dans le dossier ; aucun essai ne mesure l'égalité entre dossiers,
  qui tient à la dérivation d'une clé par dossier.

Le **retour arrière** hors ligne reste accepté (§4.3) : une image ancienne
entière se monte et ses noms s'ouvrent. Un essai l'affirme.

### 13.4 Volumes 0.19 et 0.20

Le chemin soigné est le **volume chiffré neuf** (décision du §11 :
reformater la partition d'essai). Sur un volume chiffré d'avant, rien
n'est réécrit :

- `home` y reste un compte en clair (comptes existants gardés tels quels),
  avec ses noms et contenus en clair ;
- les dossiers privés `prive/*` déjà créés gardent leurs **noms en clair**
  (dossiers non vides : pas de réécriture en route) ; leur contenu reste
  chiffré comme avant ;
- les **blocs libres** gardent ce qu'on y a écrit en clair avant, jusqu'à
  leur réemploi.

**Il n'y a pas de réactivation** : le service refuse `Activate` sur un
volume déjà chiffré (`Exists`, essai `activation_reformats_then_private_folders_are_encrypted`),
et c'est voulu (une activation détruit tout). Pour tout avoir sous clé
sur un volume chiffré d'avant 0.21.0 :

1. sauvegarder ce qui doit l'être (le protocole lit tout, une fois
   déverrouillé) ;
2. rendre la partition vierge **hors de Silex** : effacer ses quatre
   superblocs (blocs 0 et 1, et les deux derniers blocs de la partition),
   par exemple par `blkdiscard` de la partition, ou en réécrivant ces
   blocs ;
3. démarrer : `ardoised` trouve une partition vierge et la formate en
   clair ;
4. activer depuis le bureau : reformatage chiffré (§12), `home` et noms
   sous clé ; les réseaux sont à ressaisir.

L'état global du chiffrement (`KeyState`) ne dit pas la couverture : un
volume 0.19 activé répond `Locked` ou `Unlocked` comme un volume 0.21,
alors que son `home` et ses noms existants sont en clair.

### 13.5 Essais

| Propriété | Essai |
|---|---|
| Confidentialité des noms | `noms::confidentiality_no_name_of_a_sealed_dir_reaches_the_image` : noms absents de l'image, témoin clair présent ; scénario Silex `chiffre` : `.reseau` et `grand.bin` absents de la partition |
| Liaison | `a_name_bound_to_another_object_or_kind_is_refused`, `a_name_copied_into_another_dir_is_refused`, `a_sealed_name_opens_only_for_its_dir_object_and_kind` |
| Authenticité | `a_forged_name_is_refused_without_panic` : chaque bit d'un nom scellé retourné un à un (un sur 61 sous Miri) ; `a_flipped_bit_in_a_stored_name_is_refused_through_the_engine` : cinq bits choisis (empreinte, nonce, chiffré, étiquette) posés sur disque, refusés par l'écrivain puis par un lecteur après validation |
| Verrouillé | `noms` : aucun nom rendu, `check` sain ; `ardoise-serve` : `home` et `prive` muets (`Locked`) ; `chiffrement` : créer, retirer, renommer refusés, rien en attente |
| Sans aléa | aucun nom scellé, image identique à l'octet |
| Usage déverrouillé | 150 fichiers : chercher, renommer, remplacer, déplacer, retirer, pages, relecture, `check` ; 40 noms listés par le client, chacun une fois, y compris en retirant pendant le parcours |
| Rotation | chaque nom rescellé : la clé neuve les ouvre, l'ancienne phrase n'ouvre plus rien ; l'image d'avant garde ses noms sous l'ancienne clé |
| Limites | `limits_shape_sizes_and_dates_stay_visible_and_rollback_is_accepted` : taille, dates, forme et nombre d'entrées visibles, retour arrière accepté, l'ancien nom rendu ; `a_sealed_name_shows_only_its_length_bucket` : la tranche de 32 octets visible, deux scellements du même nom distincts hors hachage |
| Lecteur indépendant | `outils/lire.py` vérifie sans clé la forme des noms scellés et liste le dossier `chiffre`, à l'identique d'Ardoise sur le corpus |
