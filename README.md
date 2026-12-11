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
| Réserve d'espace | btrfs, ext4 | **oui** : 2 %, pour qu'une suppression passe toujours |
| Quotas par projet | XFS, btrfs | **oui**, en *domaines* comptés exactement au bloc |
| Journal | ext3/4, XFS | **non** : la copie sur écriture le rend inutile |
| Clés de dossier hachées | ext4 (`htree`), btrfs | **non** : la clé est le nom lui-même, aucune collision fabriquée |
| Déduplication | ZFS | **non** : sa table coûte trop de mémoire pour ce qu'elle rend |
| Liens physiques et symboliques | Unix | **non** : une poignée de dossier confine par construction |
| `.` et `..` côté serveur | Unix | **non** : aucun chemin ne remonte |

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

**0.3.2 — format v2 : Ardoise lit, elle n'écrit pas encore en ligne ; le banc d'essai des coupures est prêt.**

| Fait | Pas encore |
|---|---|
| format v2 à l'octet (`ardoise-format`), décodeurs stricts, bits de fonctionnalité | écriture en ligne, lots atomiques, quotas, preuve des coupures (A.2) |
| montage sur quatre copies du superbloc, lecture vérifiée sous budget | cache des blocs et des dossiers (A.3) |
| construction d'image hors ligne en flux (`mkfs`), vérification complète en flux (`check`) | service `fs` sur Silex (A.4, A.5) |
| fuzzing d'images hostiles, mutations, Miri | instantanés (A.6) |
| disque simulé (`ardoise-sim`) : journal des écritures et vidages, tous les états possibles après une coupure (pertes, réordonnancements, déchirures à 512 octets), échecs injectés | son emploi sur l'écriture (A.2) |
| image de référence figée, relue à l'identique par un lecteur Python indépendant | CRC32C matériel |
| place du chiffrement par utilisateur × application réservée (contenus et noms), refusée tant qu'il n'est pas écrit | chiffrement authentifié (jalon 3.9 de Silex) |

## Essayer en trois commandes

Il faut Rust 1.96 (la chaîne est fixée par `rust-toolchain.toml`).

```sh
cargo run --release -p ardoise -- mkfs docs ardoise.img   # une image du dossier docs
cargo run --release -p ardoise -- ls ardoise.img design   # lister
cargo run --release -p ardoise -- check ardoise.img       # tout relire, tout vérifier
```

```text
ardoise.img : 145 blocs (580 Kio), 13 objets, 40 blocs utilisés
-         49346  conception.md
-          2953  questions-ouvertes.md
volume : 145 blocs, génération 1, 40 blocs utilisés, réserve 18
…
13 objets, 9 fichiers, 3 dossiers, 68765 octets, 40 blocs atteints, 40 blocs lus
sain
```

Puis `ardoise cat ardoise.img design/conception.md` relit un fichier en
vérifiant la somme de chaque étendue. Abîmez un octet de l'image et
relancez `check` : il dit quel bloc, quel objet, quelle règle. Code de
sortie : 0 sain, 1 arbre corrompu, 2 image illisible, commande fautive ou sortie fermée,
3 arbre sain mais copies de superbloc dégradées (refusée, illisible, ou
miroir qui ne dit pas la même chose que son primaire).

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
| taille du code hors tests (format et cœur) | ≈ 3 600 lignes, pour une cible de 5 500 avec l'écriture |
| tests | 151 (dont 19 du disque simulé, hors Miri : aucune ligne `unsafe` ni arithmétique de pointeur à y vérifier), les autres aussi passés sous Miri (sauf les plus lourds, ignorés sous Miri et qui le disent) |

## Place dans Silex

Silex est découpé en projets à noms de pierres, chacun dans son dépôt :
Silex (l'assemblage), Basalte (le noyau), Galet (le chargeur), Jaspe (la
boîte à outils graphique), Pyrite (le compilateur et la bibliothèque
standard), Géode (les applications) et **Ardoise** (les fichiers).

Ardoise tient le format, le cœur, l'outil hôte et, à terme, le service
`fs` et son protocole. Elle ne décide pas **qui** reçoit quel dossier
(c'est `permd`, dans Silex) : elle fournit le mécanisme (poignées de
dossier, domaines de quota).

Priorités, dans l'ordre : **sécurité, performance, légèreté, qualité,
stabilité, beauté**. Bibliothèques `no_std` + `alloc`, sans `unsafe`,
sans aucune dépendance tierce ; TDD strict, tests de mutation, fuzzing.

## Construire et vérifier

```sh
./check.sh            # fmt, clippy, tests, doc, no_std, aucun C, lecteur indépendant, fuzzing court, Miri
./check.sh --no-miri  # sans Miri
scripts/mutations.sh ardoise-format                        # campagne de mutations
cargo run --release -p ardoise-fuzz --bin ardoise-fuzz -- image --seconds 60  # fuzzing d'images hostiles
cargo run --release -p ardoise-fuzz --bin ardoise-mesure   # débits
python3 outils/lire.py tests/vecteurs/reference.img        # lecteur indépendant
```

## Feuille de route

| Jalon | Version | Où | Contenu |
|---|---|---|---|
| — | 0.1.0 | — | projet et conception (fait) |
| A.1 | 0.2.0 | hôte | format v1, lecture vérifiée, outil `mkfs`/`ls`/`cat`/`check`, fuzzing d'images hostiles (fait) |
| relecture n° 1 | 0.2.1 à 0.3.x | hôte | les 21 constats de la relecture adversariale, format v2 (en cours) |
| A.2 | 0.4.0 | hôte | écriture COW, lots atomiques, quotas, preuve des coupures, `scrub` |
| A.3 | 0.5.0 | hôte | cache partagé, lectures parallèles, protocole `silex-proto-fs` |
| A.4 | 0.6.0 | Silex | service `fs` en lecture |
| A.5 | 0.7.0 | Silex | service `fs` en écriture |
| A.6 | 0.8.0 | hôte puis Silex | instantanés |

## Documentation

- [Conception](docs/design/conception.md) — frontière, menace, état de
  l'art, **format v2 à l'octet**, décisions.
- [Questions ouvertes](docs/design/questions-ouvertes.md).
- [Plans des jalons](docs/plans/00-regles-communes.md).
- [Journal des versions](CHANGELOG.md).

## Licence

MIT OR Apache-2.0 (voir `LICENSE-MIT`, `LICENSE-APACHE` et `NOTICE`).
