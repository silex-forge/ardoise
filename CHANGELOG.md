# Changelog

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
