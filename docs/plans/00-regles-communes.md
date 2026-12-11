# Règles communes à tous les jalons d'Ardoise

S'appliquent à chaque plan de ce dossier ; un plan ne les répète pas. Les
renvois « conception 5.x » désignent la [conception](../design/conception.md),
« QO-n » les [questions ouvertes](../design/questions-ouvertes.md).

## Versions et jalons

0.1.0 a livré le projet et sa conception. Le jalon A.N livre la version
**0.(N+1).0** ; chaque commit intermédiaire d'un jalon est une version de
correctif (0.N.x) avec son entrée dans `CHANGELOG.md` et `VERSION` à jour,
dans le même commit.

| Jalon | Version | Où | Plan | Dépend de |
|---|---|---|---|---|
| A.1 | 0.2.0 | hôte | [Format et lecture](a1-format-lecture.md) | rien |
| relecture n° 1 | 0.2.1 à 0.3.x | hôte | constats de la relecture adversariale, format v2 (conception, section 5) | A.1 |
| A.2 | 0.4.0 | hôte | [Écriture, coupures, quotas](a2-ecriture.md) | A.1 |
| A.3 | 0.5.0 | hôte | [Cache, parallélisme, protocole](a3-cache-protocole.md) | A.2 ; explorateur d'entrelacements de Basalte (s'il existe en crate) |
| A.4 | 0.6.0 | Silex | [Service `fs` en lecture](a4-service-lecture.md) | A.3 ; Silex 3.1 (`silex-rt`), 3.2 (`blocksvc`) ; Basalte : K1, N12 |
| A.5 | 0.7.0 | Silex | [Service `fs` en écriture](a5-service-ecriture.md) | A.4 ; Silex 3.2 (`flush`, `NotDurable`), 3.6 (`permd`) |
| A.6 | 0.8.0 | hôte puis Silex | [Instantanés](a6-instantanes.md) | A.5 ; après l'étape 3 de Silex |

A.1 à A.3 se font **entièrement sur l'hôte** et ne dépendent d'aucun autre
projet. Silex épingle la révision d'Ardoise qu'il assemble (fichier
`ardoise.rev` de Silex).

## Méthode

- **TDD strict** : chaque tâche commence par un test qui échoue (on le
  voit échouer), puis le code minimal, puis le nettoyage. Chaque test
  important échoue sur une mutation volontaire, consignée dans le plan ;
  une mutation survivante de `cargo mutants` est un test à écrire.
- Bibliothèques `no_std` + `alloc`, `#![forbid(unsafe_code)]`, documentation
  exigée ; aucune panique atteignable depuis une entrée
  (`clippy::unwrap_used`, `expect_used`, `panic`, `indexing_slicing`,
  `arithmetic_side_effects` et les conversions lossy refusés).
- **Une image est une entrée hostile** : erreurs typées, aucune boucle ni
  récursion non bornée, travail et mémoire bornés par des plafonds
  explicites, prouvés par compteur.
- Toute borne est une constante nommée, documentée, testée **à la borne et
  à la borne + 1**.
- Aucune dépendance tierce, ni à l'exécution ni pour les tests.
- Code en anglais, commentaires et documentation en français.
- Multi-fil là où c'est utile : le lecteur est `Sync` (lectures
  concurrentes sur `&self`) ; la validation des lots est **un seul** fil
  par choix (l'ordre des écritures est l'argument de cohérence).

## Porte de qualité (locale, depuis la racine)

`./check.sh` (sur une machine partagée : dans un cgroup à mémoire
plafonnée, sans swap, sur des cœurs réservés, par exemple
`systemd-run --user --scope -p MemoryMax=4G -p MemorySwapMax=0 taskset -c 14-15 nice -n 15 ./check.sh`) :

1. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` ;
2. `cargo test` (unitaires, propriétés, vecteurs figés) ;
3. `cargo doc` sans avertissement ;
4. construction de `ardoise-format` et `ardoise-core` pour
   `x86_64-unknown-none` (preuve du `no_std`) ;
5. lecteur indépendant : `outils/lire.py`, écrit d'après la seule
   spécification, tire de l'image de référence la liste versée ;
6. fuzzing maison, déterministe (`ardoise-fuzz`, `FUZZ_SECONDS` par
   cible), sous `ulimit -v` et délai par cible ;
7. Miri sur chaque test des bibliothèques, un processus par test, avec un
   plafond de durée par test.

Campagne de mutations à chaque jalon :
`scripts/mutations.sh ardoise-format` et `scripts/mutations.sh
ardoise-core` (mémoire virtuelle plafonnée, délai par mutant, copies de
travail sous `target/` ; résultat consigné dans le `CHANGELOG.md`).

**Allocation bornée.** Aucun champ lu sur le disque (longueur, nombre
d'entrées, profondeur, taille) ne pilote une allocation : chaque
structure a un test qui le prouve par un allocateur compteur
(`crates/ardoise-fuzz/tests/allocation.rs`), et le pic de tout l'outil sur
une image mutée reste proportionnel à la taille **réelle** de l'image.

## Tests d'attaque

- Images hostiles : mutations **ciblées** de chaque champ de chaque
  structure (valeurs limites, bits inversés, valeurs au hasard), sommes
  **recalculées** jusqu'au superbloc pour que la mutation passe les sommes
  et atteigne les vérifications de structure ; jamais de panique ; blocs
  lus ≤ borne annoncée ; erreur typée ou résultat cohérent.
- Coupures (dès A.2) : exploration de tous les préfixes des écritures et
  des réordonnancements permis entre deux vidages, écritures déchirées
  comprises.
- Couverture du fuzzing mesurée : chaque champ de chaque structure muté,
  issues comptées par genre d'erreur.

## Publication

Dépôt local tant que le propriétaire n'a pas créé le dépôt distant ; une
fois public, chaque version suit les règles de publication du
propriétaire (CI verte avant le tag, notes de version extraites du
`CHANGELOG.md`).
