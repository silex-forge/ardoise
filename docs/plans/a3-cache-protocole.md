# Jalon A.3 — cache, parallélisme et protocole, sur l'hôte

**Objectif :** ce dont le service a besoin, prouvé avant Silex : un cache
de blocs partagé entre fils, des lectures concurrentes mesurées, `check`
et `scrub` parallèles, et le protocole `silex-proto-fs` 1.0 encodé,
décodé et fuzzé.

**Version :** le protocole est livré en **0.6.0** (2026-12-13, en avance sur le cache, à la demande du premier bureau : `ardoise-proto`, `ardoise-serve`, `docs/design/protocole-fichiers.md` ; étiquette `SFS1`, crate nommée `ardoise-proto` et non `silex-proto-fs`) ; le cache et le parallélisme restent à faire. **Dépendances :** A.2 ; l'explorateur
d'entrelacements de Basalte s'il existe en crate (sinon : fils réels et
propriétés, écart noté).

## Ce que le jalon prouve

- Cache de 8 Mio, 16 éclats (hachage du numéro de bloc), un verrou par
  éclat, LRU par éclat ; un bloc vérifié une seule fois à son entrée dans
  le cache ; jamais une donnée non vérifiée rendue (QO-4).
- 8 lecteurs concurrents, sommes justes ; mesures `open + read 4 Kio` en
  cache et hors cache, `ls` de 1 000 entrées (cibles de l'étape 3 :
  < 30 µs / < 150 µs, < 20 ms).
- `silex-proto-fs` 1.0 (`b"SFS1"`) : chaque message, aller-retour ;
  refus de chaque champ (`BadMessage`) ; fuzzing ; les méthodes
  d'écriture existent.
- `check` et `scrub` parallèles (un fil par sous-arbre de la table des
  objets), résultat identique au parcours séquentiel.
