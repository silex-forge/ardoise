# Jalon A.1 — format et lecture, sur l'hôte

**Objectif :** le format v1 (conception, section 5) est codé à l'octet,
une image est construite depuis une arborescence de l'hôte, montée, lue et
vérifiée ; toute image fabriquée est refusée proprement, sans panique, en
travail borné.

**Version :** tâches → 0.1.k ; fin du jalon → **0.2.0**. **État : fait (0.2.0)** ; bilan en fin de plan.

**Taille visée (hors tests) :** `ardoise-format` < 2 000 lignes ;
`ardoise-core` (lecture et construction) < 1 800 ; outil < 500.

**Dépendances :** aucune (hôte seul).

## Ce que le jalon prouve

- Chaque structure s'encode et se décode à l'identique ; tout champ hors
  règle est refusé par une erreur typée.
- CRC32C est juste (RFC 3720 B.4, valeur de contrôle `123456789`), en
  version table à 8 octets par pas, égale à la version bit à bit.
- Le montage choisit la bonne copie parmi les quatre superblocs, quelles
  que soient celles qui sont abîmées.
- Une arborescence aléatoire passée par `mkfs` se relit identique (noms,
  genres, contenus, tailles), et `check` la déclare saine.
- Une image mutée (chaque champ de chaque structure, sommes recalculées)
  ne fait jamais paniquer, ne lit jamais plus que la borne annoncée, et
  rend une erreur typée ou un résultat cohérent.
- Des vecteurs d'images figés (image de référence versée au dépôt) se
  relisent : le format ne dérive pas sans qu'un test le dise.

## Tâches (dans l'ordre, chacune test d'abord)

1. `ardoise-format` : constantes et limites ; CRC32C (bit à bit de
   référence, tables) ; lecteurs d'octets bornés.
2. Pointeur, en-tête de nœud, étendue, enregistrement de domaine.
3. Superbloc (encodage, décodage, validité, choix au montage).
4. Nœud d'objet (rangements, règles croisées).
5. Blocs de radix, bloc de bits, nœuds d'arbre B+ (étendues, dossier),
   noms.
6. `ardoise-core` : trait `BlockDevice`, budget de travail, montage
   (rapport des quatre copies).
7. Lecture : table des objets, nœud, données (en ligne, étendues, arbre),
   trous ; dossier (recherche, liste paginée) ; résolution de chemin.
8. Construction d'image (`build`) : arborescence en mémoire → blocs,
   superblocs, carte d'espace.
9. `check` : parcours complet itératif, objets vus une fois, parents,
   carte d'espace exacte, blocs partagés refusés.
10. Outil `ardoise mkfs | ls | cat | check`.
11. `ardoise-fuzz` : générateur, propriétés aller-retour, mutations
    ciblées avec sommes recalculées, cibles de décodage, couverture ;
    vecteurs figés ; mesure de débit.

## Mutations volontaires attendues (chacune tue au moins un test)

Comparaison de somme retirée ; niveau non décrémenté ; borne `<` changée
en `<=` sur les limites ; réservé non vérifié ; génération de naissance
non comparée à la génération montée ; ordre des clés non vérifié ;
étendue hors volume acceptée ; choix du superbloc par la plus basse
génération ; budget non débité.

## Hors du jalon

Écriture en ligne (A.2), cache (A.3), service (A.4).

## Bilan (0.2.0)

- Taille hors tests et lignes vides ou de commentaire : `ardoise-format`
  ≈ 1 470 lignes, `ardoise-core` ≈ 1 540, outil ≈ 350 : sous les cibles.
- Mutations : voir l'entrée 0.2.0 du `CHANGELOG.md` ; chaque survivante a
  reçu un test (`crates/*/tests/mutants.rs`), a fait retirer une branche
  morte, ou est consignée comme équivalente avec sa raison.
- Écarts : la tâche 11 a ajouté un lecteur Python indépendant
  (`outils/lire.py`) et la preuve d'allocation bornée par compteur
  (`crates/ardoise-fuzz/tests/allocation.rs`), qui n'étaient pas au plan.
- Coût connu : sans cache, une recherche dans un dossier relit et
  revérifie toute sa chaîne de blocs (≈ 83 µs pour un dossier de 2 000
  entrées sur l'hôte) ; le cache de blocs vérifiés est l'objet d'A.3.
