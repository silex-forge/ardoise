# Jalon A.2 — écriture, sur l'hôte

**Objectif :** `ardoise-core` écrit par copie sur écriture et valide par
lots ; le volume survit à une coupure à **toute** écriture, prouvé par
exploration exhaustive sur un disque simulé ; quotas exacts au bloc ;
lots atomiques sur plusieurs fichiers ; lecture seule au premier échec ;
vérification en ligne.

**Version :** tâches → 0.3.k (après la relecture n° 1) ; fin du jalon → **0.4.0**.

**Taille visée (hors tests) :** `ardoise-core` (écriture) < 2 000 lignes
de plus ; `ardoise-sim` sans borne (développement) ; outil < 300 de plus.

**Dépendances :** A.1.

## Décisions

- Les écritures modifient un arbre **en mémoire** (blocs sales sans
  adresse) ; **allocation retardée** : les blocs sont choisis à la
  validation, premier ajustement depuis un curseur, étendues ≤ 16 blocs.
- Écriture partielle d'un bloc : le bloc est relu, complété, réécrit
  entier ; un trou se lit en zéros sans bloc ; jamais un bloc publié
  partiellement écrit.
- Modification = `max(horloge, précédente + 1 ns)` : strictement
  croissante par objet.
- Validation (un seul fil) : geler, allouer, sommes (données puis nœuds,
  du bas vers la racine), écrire, `flush`, superbloc + miroir, `flush`,
  puis seulement libérer pour réemploi les blocs morts.
- Échec d'écriture ou de vidage, ou `NotDurable` sans `allow_volatile` :
  lecture seule, la génération précédente reste la dernière.
- `apply` : ≤ 64 opérations (`Rename{replace}`, `Remove`, `CreateDir`,
  `Truncate`) sur ≤ 4 dossiers ; toutes les vérifications avant toute
  modification ; une seule génération.
- Création exclusive (`Exists`), `rename` remplaçant atomique, `rename`
  d'un dossier dans son propre sous-arbre refusé (champ parent), dossier
  entre domaines refusé (`CrossDomain`), fichier recompté en O(1).
- Domaines : création, limite, usage exact au bloc à la naissance,
  `QuotaExceeded` sans effet ; réserve (conception 5.11) consommée par le
  système et la validation seulement ; une suppression passe toujours.
- `scrub` par pas bornés (≤ 1 024 blocs par appel) : vérifie toute somme,
  répare les superblocs et miroirs, rapporte le reste.

## Preuves

- **`ardoise-sim`** : disque en mémoire qui enregistre écritures et
  vidages ; pour des suites d'opérations tirées (création, écriture,
  `rename` remplaçant, `apply`, `remove`, `truncate`, `sync`), coupure
  après **chaque** écriture, avec (a) écritures non vidées perdues,
  (b) tout sous-ensemble des écritures non vidées arrivé (réordonnancement
  entre deux vidages), (c) un bloc déchiré à 512 octets ; remontage →
  état **exactement** égal à une génération validée du modèle ; toute
  opération dont le `sync` a répondu `Ok` est présente.
- **Modèle de référence** `chemin → contenu` + domaines : quotas jamais
  dépassés, usage = somme des blocs comptés, la réserve suffit à une
  suppression, `apply` tout ou rien.
- **Échecs injectés** : écriture ou vidage en échec au hasard → lecture
  seule, aucune génération partielle.
- Fuzzing des opérations de `apply`.
- `check` vert après toute suite d'opérations.

## Tâches

1. `ardoise-sim` (fait en 0.3.2 : journal, états après coupure, échecs
   injectés) et modèle de référence (fait en 0.3.3 : `ardoise_sim::model`,
   et le banc `ardoise_sim::world` qui mène le cœur et le modèle ensemble).
2. Arbre en mémoire, écriture COW, allocation retardée, sommes,
   validation, libérations différées, réserve (fait en 0.3.3).
3. Domaines (fait en 0.3.3).
4. `rename` remplaçant, création exclusive, `apply` (fait en 0.3.3).
5. Lecture seule sur échec ; `scrub` (fait en 0.3.3).
6. Outil : `put`, `rm`, `mkdir`, `scrub` (fait en 0.3.3).
7. Campagne de coupures (faite en 0.3.3, avec les échecs injectés et les
   deux cibles de fuzzing `write` et `write_hostile`), mesures (faites en
   0.3.3 : `sync` de 1 Mio, blocs écrits par opération), mutations
   (0.4.0 : `commit.rs`, `scrub.rs` et `tree.rs`, 182 mutants ; `write.rs`,
   268 mutants, non lancé).

Jalon clos en 0.4.0. Reste dit, non fait : la campagne de mutations de
`write.rs` ; un test déterministe de la branche qui rend aussitôt un bloc
de carte alloué pour une feuille finalement vide (atteinte seulement sur
un volume d'au moins trois feuilles de carte, quand une feuille ne porte
plus que d'anciens blocs de la carte) ; l'effet du curseur d'allocation
sur un volume de plusieurs feuilles presque plein (un mutant y ferait
répondre `NoSpace` trop tôt, jamais allouer un bloc occupé).

Écart de méthode en 0.3.3, dit tel quel : le cœur de l'écriture a été
écrit avant ses tests, pas après un test rouge ; les tests sont venus
ensuite et ont trouvé quatre défauts, la relecture trois, la rédaction de
la conception un (liste dans le journal des versions), tous corrigés avant
le premier commit. Le test de non-fuite a été vérifié rouge en retirant la
ligne qu'il garde.
