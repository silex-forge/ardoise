# Changelog

## 0.1.0 — 2026-12-11 · « La pierre et ses feuillets »

Naissance du projet : Ardoise, le système de fichiers de Silex.

- Espace de travail Cargo : `ardoise-format`, `ardoise-core` (squelettes `no_std`, sans `unsafe`), `ardoise` (outil hôte), `ardoise-fuzz` ; lints stricts (arithmétique vérifiée, aucune panique, aucune conversion avec perte) ; chaîne 1.96.0 et cible `x86_64-unknown-none`.
- Porte de qualité `check.sh` : fmt, clippy, tests, doc, construction `no_std`, fuzzing court, Miri par processus avec plafond de durée par test ; intégration continue (push sur `main`, `pull_request`, `workflow_dispatch`, Miri en un travail par crate de 20 minutes au plus).
- Conception : frontière, modèle de menace (images fabriquées, pilote menteur, application hostile, coupures), idées reprises d'ext4, btrfs, ZFS, bcachefs, XFS, F2FS et APFS avec verdict, raison, coût et piège, **format v1 spécifié à l'octet** (superblocs alternés et miroirs, pointeurs de 32 octets à génération de naissance et somme, radix, nœuds, étendues sommées, arbres B+ de dossier et d'étendues, domaines, réserve, limites), cohérence après coupure, décisions sur Q-A1 à Q-A4, Q3, Q4 et Q10.
- Écarts assumés au brouillon : dossiers indexés par le nom seul (sans hachage), blocs de radix et de carte sans en-tête, champs parent et blocs comptés dans le nœud, numérotation A.N → 0.(N+1).0.
- Questions ouvertes QO-1 à QO-6 ; plans des jalons A.1 à A.6 et règles communes.
- Licences MIT et Apache-2.0, `NOTICE`.
