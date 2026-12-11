# Changelog

## 0.2.2 — 2026-12-11 · « Les bornes dites »

Première passe sur la relecture adversariale n° 1 d'A.1 (21 constats) : tout ce qui ne change pas l'agencement du format. Les preuves de la relecture deviennent des tests de non-régression (`crates/ardoise-fuzz/tests/relecture.rs`), chacun rouge avant sa correction et à l'erreur exacte.

- **C2, construction** : un volume dont les miroirs N − 2, N − 1 tombent dans une feuille de carte que les blocs construits n'atteignent pas (N = 32 769, 65 537…) était construit avec une carte qui les ignorait : `check` le refusait. La construction ajoute la ou les feuilles des miroirs ; propriété `every_size_around_leaf_boundaries_builds_a_sane_volume` (`tests/espace.rs`) : tailles 64 à 66, chaque multiple de 32 768 jusqu'à 2²⁰ × 32 768 à ± 2, la plus grande taille ; à chaque fois construction, montage, `check` sans erreur et les quatre superblocs alloués.
- **I3, domaines** : au plus 32 768 domaines (table de 1 Mio), écrit dans la spécification (5.11, 5.12) et appliqué par `validate_domains` ; la borne est acceptée, 32 769 refusé (`p5`).
- **m3** : le domaine 0 est le système (genre 0, identité 0, limite `u64::MAX`), aucun autre domaine n'est de genre système ; nouvelle règle `BadSystemDomain` (`p4`).
- **m2** : un fichier fait au plus 2³² blocs, bornes comprises (spécification 5.9 alignée sur 5.12, `p6`).
- **m4** : `resolve` vérifie que le nœud atteint a le genre que l'entrée annonce (`p7`).
- **m5** : `check` compare les quatre copies du superbloc (`MountReport::degraded`) ; code de sortie 3 quand l'arbre est sain mais une copie est refusée, illisible, ou dit autre chose que son jumeau (génération, contenu, l'un écrit et l'autre vide) ; une case dont le primaire et le miroir sont illisibles ou refusés tous deux (égaux entre eux) compte aussi.
- **m6** : `ardoise-fuzz` a un binaire par défaut ; la commande de fuzzing du README marche.
- **m7** : `ls` échappe toute la catégorie Unicode `Cf` (U+00AD, U+061C, U+200B–U+200F, U+2060–U+2064, U+FEFF…), U+2028, U+2029, les sélecteurs de variante et les étiquettes.
- **m8** : `cat` débite un budget par lecture d'un Mio et non pour toute la commande : un fichier sain de toute taille se lit.
- **m9** : le mutant « équivalent » de la borne `n > 369` du nœud de dossier ne l'était que pour l'acceptation ; un test fixe l'erreur rendue à la borne exacte et le tue.
- **I8, mutants manuels de la relecture** : M2 (bloc atteint dans une feuille de carte absente), M3 (étendue d'arbre au-delà de la taille, à la lecture), M4 (trou lu dans un tampon sale), M5 (clé égale à la borne haute), M14 (compte de blocs d'un objet), M16 (blocs utilisés du superbloc) ont chacun leur test et sont tués. Lot complet des mutants manuels de cette version (24, appliqués un à un, fichier rétabli et retouché pour que la compilation suivante reparte de la source) : 23 tués, 1 équivalent justifié (`checked_sub` → `saturating_sub` dans la pose des miroirs : la saturation ne survient que si N − 2 est dans la feuille précédente, et pose alors le bit 0, qui est N − 1, posé de toute façon).
- **Affirmations corrigées** : l'entrée 0.1.2 disait le pic de mémoire « sous 0,5 × la taille réelle de l'image » : c'était vrai des 300 images mutées par champ, faux d'une image forgée (partage, DAG, dossier large : la relecture mesure 2 000 ×) ; la correction de fond vient avec la vérification en flux du format v2. L'entrée 0.2.0 disait équivalent le survivant `n > 369` : voir m9.

## 0.2.1 — 2026-12-11 · « La vitrine »

Le dépôt devient public : README refait, première intégration continue verte.

- README : ce qu'est Ardoise, ce qu'elle reprend d'ext4, de btrfs et de ZFS et ce qu'elle écarte (journal, clés hachées, déduplication, liens), état honnête (lecture seulement), essai de l'outil en trois commandes, chiffres mesurés.
- Intégration continue : la première exécution (0.2.0) est entièrement verte ; tag `v0.2.0` et sa publication.
- Miri : `read_at_offsets_and_end_of_file` passe de 414 s à 140 s sous Miri (plafond de 300 s en intégration continue). Sous Miri, il garde un fichier par forme (vide, en ligne, une étendue, deux étendues) et les positions qui franchissent une frontière de bloc, d'étendue ou de fin ; `gros` et `d/été.txt` restent relus en entier sous Miri par `round_trip_every_file`, et les débuts de lecture 1, 4 096, 65 536 et `len / 2` sont des positions intérieures que 4 095, 4 097 et 65 535 franchissent déjà. Hors Miri, rien ne change.

## 0.2.0 — 2026-12-11 · « La pierre se lit »

Fin du jalon A.1 (format et lecture, sur l'hôte) : vecteurs figés, lecteur indépendant, mesures, campagnes de mutations.

- **Vecteurs figés** : `tests/vecteurs/reference.img` (128 blocs : en ligne, liste d'étendues, dossier à arbre interne, noms accentués, fichier et dossier vides) et sa liste `reference.txt` ; la construction doit refaire l'image à l'octet, la lecture doit en tirer la liste, `check` doit la trouver saine. Régénération délibérée par `cargo run -p ardoise-fuzz --bin ardoise-vecteurs`.
- **Lecteur indépendant** `outils/lire.py` (Python, bibliothèque standard seule), écrit d'après la seule spécification : `check.sh` exige qu'il lise l'image de référence comme Ardoise.
- **Mesures** `ardoise-mesure` (volume en mémoire, profil release, machine partagée) : CRC32C logiciel ≈ 680 Mio/s, `mkfs` ≈ 410 Mio/s, lecture séquentielle vérifiée ≈ 380 Mio/s, `check` complet ≈ 470 Mio/s, recherche dans un dossier de 2 000 entrées ≈ 83 µs (sans cache, chaque recherche relit et revérifie quatre blocs : le cache vient en A.3).
- **Mutations** (`scripts/mutations.sh`, mémoire et délai plafonnés, copies sous `target/`) :
  - `ardoise-format` : 508 mutants, 418 tués d'emblée, 50 survivants, 40 non viables ; 22 tests ajoutés (`tests/mutants.rs`, bornes exactes des nombres d'entrées, tailles maximales, parités, positions) ; restent 1 survivant dit équivalent (*corrigé en 0.2.2 : équivalent pour l'acceptation, pas pour l'erreur rendue ; tué*) (borne `n > 369` du décodage d'un nœud de dossier : 369 entrées de 11 octets sont impossibles, il n'existe que 125 noms valides d'un octet).
  - `ardoise-core` : 278 mutants, 163 tués d'emblée, 49 survivants, 61 non viables, 5 délais ; 19 tests ajoutés (`tests/mutants.rs` : images retouchées à la main, sommes recalculées, pour chaque contrôle de `check` et de la lecture ; volume rempli exactement ; dossier de 65 536 entrées ; arbre d'étendues à deux niveaux) ; restent 2 survivants sur le plafond défensif de 1 Mio de la table des domaines, qu'aucune image construite n'atteint.
  - **Défaut trouvé** : `check` ne vérifiait pas les bornes des sous-arbres (clé interne d'un dossier ou d'un arbre d'étendues incohérente avec la feuille qu'elle désigne) alors que la lecture les refusait ; `check` les vérifie désormais avec la même fonction que la lecture.
- Code simplifié là où une mutation survivante révélait une branche morte : accesseurs `pos` inutilisés, garde `i > 0` de `check_extent_order`, boucle de `radix_height_for`, contrôle de taille redondant de `build`, `volume_bytes`, branches inatteignables de `check` (lecture courte de la table, double comparaison du compte de la carte, borne déjà garantie), filtre équivalent de `read_content`.
- Porte de qualité : lecteur indépendant ; règles communes à jour (cgroup à mémoire plafonnée, allocation bornée prouvée par compteur, campagnes de mutations).

## 0.1.2 — 2026-12-11 · « Lire sans croire »

Jalon A.1, tâches 6 à 11 (sauf vecteurs figés, mesures et campagne de mutations, qui closent le jalon) : montage, lecture vérifiée, construction d'image, vérification complète, outil hôte, fuzzing d'images hostiles.

- `ardoise-core` : traits `BlockDevice` (lecture par `&self`, partageable entre fils) et `BlockDeviceMut`, volume en mémoire `MemDevice` ; `Budget` de blocs lus, débité avant chaque lecture (`WorkLimit`). Montage sur les quatre copies du superbloc (génération la plus haute, primaire à égalité), rapport par copie (vide, valide, refusée, illisible) et désaccord primaire-miroir.
- Lecture : table des objets par radix (niveau strictement décroissant), nœuds vérifiés contre pointeur et en-tête, données en ligne, liste ou arbre d'étendues (bornes de chaque sous-arbre vérifiées, reprise par borne haute strictement croissante), étendues lues entières et sommées avant toute copie, trous en zéros ; dossiers (recherche, liste paginée sans état par dernier nom, au plus 1 024 entrées par appel) ; résolution de chemins sans `.` ni `..`, 4 096 octets au plus. Une corruption rend `Corrupted { bloc, objet, règle }` pour cet objet seul.
- Construction hors ligne (`build`) : identifiants en largeur, données en étendues de 16 blocs, listes ou arbres d'étendues, arbres de dossier remplis par octets, radix de hauteur minimale, carte d'espace exacte (point fixe sur ses propres blocs), table des domaines (système), réserve par défaut, génération 1 dans la case 1 et son miroir.
- Vérification complète (`check`) : parcours itératif de tout ce que le superbloc désigne, sommes des données relues, bloc atteint deux fois, objets orphelins ou en cycle, parents et genres, comptes de blocs des objets et des domaines, nombre d'entrées des dossiers, carte d'espace égale aux blocs atteints ; plafonds de blocs lus, d'objets et d'erreurs. Nouvelles règles de format pour ces constats (`SharedBlock`, `OrphanObject`, `MissingObject`, `SpaceMapMismatch`, `UsageMismatch`, `EntryCountMismatch`, `UnknownDomain`).
- Outil `ardoise mkfs | ls | cat | check` : image sur l'hôte lue et écrite par positions, liens symboliques refusés, noms échappés à l'affichage (contrôles C0, C1, DEL, contrôles de direction), `SOURCE_DATE_EPOCH` respecté.
- `ardoise-fuzz` : générateur d'arborescences (noms UTF-8 variés, tailles aux frontières du format, dossiers larges, fichiers de plus de 127 étendues), carte des images saines et recalcul des sommes jusqu'au superbloc, **mutations ciblées de 107 champs** (valeurs limites, bits inversés, valeurs au hasard ; sommes recalculées 7 fois sur 8), oracle : jamais de panique, lectures ≤ budget annoncé et toutes débitées, toute mutation d'un champ strict ou sans recalcul des sommes détectée. Cibles `image`, `superblock`, `node`, `tree_node` (accepté ⇒ réencodé à l'identique) et `roundtrip`.
- **Allocation bornée** (règle de la reprise du 2026-12-11) : allocateur compteur, fil par fil ; aucun champ annoncé (nombre d'entrées jusqu'à `u32::MAX`, taille jusqu'à `u64::MAX`, noms de 255 octets, niveaux) ne fait dépasser 64 Kio au décodage d'un bloc ; sur 300 images mutées, le pic de tout l'outil reste sous 0,5 × la taille réelle de l'image (*corrigé en 0.2.2 : vrai de ces images mutées champ par champ, faux d'une image forgée avec partage ou DAG*). Le fuzzing de `check.sh` tourne sous `ulimit -v` et délai ; `scripts/mutations.sh` plafonne mémoire et durée par mutant.
- Carte d'espace remplie et comparée par octets (et non bit à bit) ; optimisation des bibliothèques en profil de test.

## 0.1.1 — 2026-12-11 · « Chaque octet à sa place »

Jalon A.1, tâches 1 à 5 : `ardoise-format` code le format v1 à l'octet.

- CRC32C logiciel (8 tables calculées à la compilation, 8 octets par pas) et version bit à bit de référence ; validé contre la RFC 3720 (annexe B.4 : 32 zéros, 32 × `FF`, suites croissante et décroissante, commande READ) et la valeur de contrôle `123456789` ; égalité des deux versions sur toutes les longueurs et toutes les coupures d'un calcul incrémental.
- Structures : pointeur de 32 octets, en-tête de nœud, étendue, enregistrement de domaine, superbloc (somme, position, case, copie, couverture des radix), nœud d'objet (quatre rangements, règles croisées d'identité, de parent, de taille, d'étendues), blocs de radix et de bits, nœuds d'arbres B+ d'étendues et de dossier, noms.
- Chaque décodeur vérifie chaque règle de la conception (section 5) et rend une erreur typée (`FormatError`, 43 variantes) ; chaque encodeur valide avant d'écrire. Lecteur et écrivain d'octets bornés (`codec`), aucune indexation ni arithmétique non vérifiée (seule exception : la recherche dans les tables de CRC32C, indice masqué sur un octet, douze fois plus rapide sous Miri).
- 34 tests : dispositions à l'octet, allers-retours, refus de chaque règle à la borne et à la borne + 1.

## 0.1.0 — 2026-12-11 · « La pierre et ses feuillets »

Naissance du projet : Ardoise, le système de fichiers de Silex.

- Espace de travail Cargo : `ardoise-format`, `ardoise-core` (squelettes `no_std`, sans `unsafe`), `ardoise` (outil hôte), `ardoise-fuzz` ; lints stricts (arithmétique vérifiée, aucune panique, aucune conversion avec perte) ; chaîne 1.96.0 et cible `x86_64-unknown-none`.
- Porte de qualité `check.sh` : fmt, clippy, tests, doc, construction `no_std`, fuzzing court, Miri par processus avec plafond de durée par test ; intégration continue (push sur `main`, `pull_request`, `workflow_dispatch`, Miri en un travail par crate de 20 minutes au plus).
- Conception : frontière, modèle de menace (images fabriquées, pilote menteur, application hostile, coupures), idées reprises d'ext4, btrfs, ZFS, bcachefs, XFS, F2FS et APFS avec verdict, raison, coût et piège, **format v1 spécifié à l'octet** (superblocs alternés et miroirs, pointeurs de 32 octets à génération de naissance et somme, radix, nœuds, étendues sommées, arbres B+ de dossier et d'étendues, domaines, réserve, limites), cohérence après coupure, décisions sur Q-A1 à Q-A4, Q3, Q4 et Q10.
- Écarts assumés au brouillon : dossiers indexés par le nom seul (sans hachage), blocs de radix et de carte sans en-tête, champs parent et blocs comptés dans le nœud, numérotation A.N → 0.(N+1).0.
- Questions ouvertes QO-1 à QO-6 ; plans des jalons A.1 à A.6 et règles communes.
- Licences MIT et Apache-2.0, `NOTICE`.
