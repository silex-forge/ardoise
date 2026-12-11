# Jalon A.5 — service `fs` en écriture, sur Silex

**Objectif :** le service écrit par lots dans un seul fil de validation,
sert `apply`, les domaines (`create_domain_dir`, `clear_domain`), `scrub`
par pas, et passe en lecture seule au premier échec. Correspond au jalon
3.4 de Silex.

**Version :** → **0.6.0**.

**Dépendances :**

| Envers | Exigence |
|---|---|
| Silex | `flush` du pilote et de `blocksvc`, réponse `NotDurable` (P3, Q10) ; `blocksvc test-drop-after=n` pour `fs-crash` ; `permd` (3.6) crée les domaines ; `xtask disk put/check` |
| Basalte | quotas de poignées (K9) ; `Memory` scellée pour `map_readonly` |

## Preuves

Scénarios `fs-write`, `fs-crash`, `fs-batch-crash`, `fs-restart`,
`fs-quota`, `fs-full`, `fs-ro-on-error`, `fs-scrub` (plan 3.4 de Silex) ;
mesure `sync` de 1 Mio < 20 ms.
