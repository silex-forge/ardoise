# Ardoise

Ardoise est le **système de fichiers du système d'exploitation Silex** :
son format sur disque, son cœur (montage, lecture vérifiée, copie sur
écriture, lots atomiques, quotas), son outil hôte et, à terme, le service
de fichiers `fs` de Silex.

L'ardoise est la pierre sur laquelle on écrit, et elle se délite en
feuillets : les instantanés, que le format prépare dès la version 1.

**État : 0.2.0 — jalon A.1 fini (format et lecture, sur l'hôte).**
`ardoise-format` code le format v1 à l'octet ; `ardoise-core` monte un
volume (quatre copies du superbloc), lit fichiers et dossiers en
vérifiant chaque somme sous un budget de blocs lus, construit une image
hors ligne et vérifie un volume entier ; l'outil `ardoise` fait `mkfs`,
`ls`, `cat` et `check` ; `ardoise-fuzz` mute chaque champ de chaque
structure d'images saines et prouve l'absence de panique, le travail et
l'allocation bornés ; une image de référence figée est relue à l'identique
par un lecteur Python indépendant. **Rien n'écrit encore en ligne** : la
copie sur écriture, les lots atomiques, les quotas et la preuve des
coupures sont le jalon A.2 ; il n'y a pas encore de cache (A.3), ni de
service sur Silex (A.4).

## Place dans Silex

Silex est un système d'exploitation en Rust à micro-noyau à capacités
(x86_64, UEFI), découpé en projets à noms de pierres, chacun dans son
dépôt :

| Projet | Rôle |
|---|---|
| Silex | le système qui assemble |
| Basalte | le noyau |
| Galet | le chargeur de démarrage |
| Jaspe | la boîte à outils graphique |
| Pyrite | le compilateur Rust et la bibliothèque standard |
| Géode | le répertoire d'applications |
| **Ardoise** | le système de fichiers |

Ardoise tient le format, le cœur, l'outil hôte, le service `fs` et son
protocole `silex-proto-fs`. Elle ne décide pas **qui** reçoit quel
dossier (c'est `permd`, dans Silex) : elle fournit le mécanisme
(poignées de dossier, domaines de quota). La table de partitions et le
service de blocs sont dans Silex.

## Principes

Priorités, dans l'ordre : **sécurité, performance, légèreté, qualité,
stabilité, beauté**.

- **Copie sur écriture** de tout l'arbre : un volume est toujours dans une
  génération validée, l'ancienne ou la nouvelle, jamais entre les deux ;
  ni journal à rejouer, ni `fsck` après une coupure.
- **Sommes partout** : CRC32C de chaque bloc de métadonnées rangé dans le
  pointeur parent, et de chaque étendue de données (≤ 64 Kio) ; une
  corruption rend `Corrupted`, jamais des données fausses.
- **Une image est une entrée hostile** : une somme juste n'authentifie
  rien ; chaque champ est vérifié, chaque descente est bornée par un
  niveau qui décroît strictement, chaque opération a un budget de blocs
  lus ; jamais de panique.
- **Pas de chemin côté serveur** : un nom n'est jamais `.` ni `..` ; une
  poignée de dossier confine par construction ; pas de liens.
- **Quotas par application** : domaines comptés au bloc, réserve de 2 %
  pour que la suppression passe toujours.
- Bibliothèques `no_std` + `alloc`, sans `unsafe`, sans aucune dépendance
  tierce ; TDD strict, tests de mutation, fuzzing des images hostiles,
  exploration des coupures.

## Construire et vérifier

```sh
./check.sh            # fmt, clippy, tests, doc, no_std, fuzzing court, Miri
./check.sh --no-miri  # sans Miri
scripts/mutations.sh ardoise-format   # campagne de mutations

cargo run --release -p ardoise -- mkfs <dossier> image.img
cargo run --release -p ardoise -- ls image.img [chemin]
cargo run --release -p ardoise -- cat image.img <chemin>
cargo run --release -p ardoise -- check image.img
cargo run --release -p ardoise-fuzz -- image --seconds 60
cargo run --release -p ardoise-fuzz --bin ardoise-mesure   # débits
python3 outils/lire.py tests/vecteurs/reference.img        # lecteur indépendant
```

## Feuille de route

| Jalon | Version | Où | Contenu |
|---|---|---|---|
| — | 0.1.0 | — | projet et conception (fait) |
| A.1 | 0.2.0 | hôte | format v1, lecture vérifiée, outil `mkfs`/`ls`/`cat`/`check`, fuzzing d'images hostiles (fait) |
| A.2 | 0.3.0 | hôte | écriture COW, lots atomiques, quotas, preuve des coupures, `scrub` |
| A.3 | 0.4.0 | hôte | cache partagé, lectures parallèles, protocole `silex-proto-fs` |
| A.4 | 0.5.0 | Silex | service `fs` en lecture |
| A.5 | 0.6.0 | Silex | service `fs` en écriture |
| A.6 | 0.7.0 | hôte puis Silex | instantanés |

## Documentation

- [Conception](docs/design/conception.md) — frontière, menace, état de
  l'art, **format v1 à l'octet**, décisions.
- [Questions ouvertes](docs/design/questions-ouvertes.md).
- [Plans des jalons](docs/plans/00-regles-communes.md).
- [Journal des versions](CHANGELOG.md).

## Licence

MIT OR Apache-2.0 (voir `LICENSE-MIT`, `LICENSE-APACHE` et `NOTICE`).
