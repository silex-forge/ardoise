# Jalon A.4 — service `fs` en lecture, sur Silex

**Objectif :** le service `fs` monte une image construite par l'outil hôte
et sert des poignées de dossier aux étiquettes sans état ; toute donnée
est vérifiée à la lecture ; sans disque valide, Silex continue sans
fichiers. Correspond au jalon 3.3 de Silex.

**Version :** à venir. En avance sur ce plan, 0.7.0 (2026-12-13) a livré `ardoised` sur un volume en mémoire, lecture et écriture, avec droits par table et non par poignées de dossier (`services/`, scénarios `fichiers` et `mort`) ; ce plan reste dû pour le volume sur disque et les poignées de dossier.

**Dépendances :**

| Envers | Exigence |
|---|---|
| Basalte | K1 : copie entre une `Memory` et l'espace de l'appelant (Q3) ; N12 : seul le détenteur de `RECEIVE`/`MANAGE` étiquette une poignée ; `handle_info` avec preuve |
| Silex | `silex-rt` (3.1) ; `blocksvc` et `silex-proto-partition` (3.2) ; `xtask disk build/ls/get` appelant l'outil `ardoise` ; démarrage en deux temps dans `init` |
| Pyrite | rien de plus que la bibliothèque standard de l'étape 3 |

## Preuves

Scénarios QEMU de Silex `fs-read`, `fs-names`, `fs-rights`, `fs-corrupt`,
`fs-nosb`, `fs-parallel`, `fs-map`, `fs-list` (plan 3.3 de Silex).
