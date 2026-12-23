#!/usr/bin/env bash
# Fabrique les images ext4 des essais d'`ardoise-ext4` : un arbre source,
# puis une image par variante de fonctionnalités, faites par `mke2fs -d`
# dans des fichiers ordinaires, sans droits d'administrateur. Rien n'est
# versé au dépôt : les images se refont à l'identique à la demande.
#
# Usage : scripts/images-ext4.sh [--refaire] <dossier>
#         (par défaut target/ext4-images ; --refaire les refait même finies)
# Résultat : <dossier>/arbre (la source, l'oracle des essais),
# <dossier>/<variante>.img, et <dossier>/disque/ (disque à table GPT du
# service `ext4d` : sain, à journal à rejouer, sans sommes, à superbloc
# absurde, à inodes absurdes) ; <dossier>/pret marque une
# fabrication finie. Outils : e2fsprogs, util-linux (sfdisk), python3.
set -euo pipefail
cd "$(dirname "$0")/.."
# Sûr entre processus (0.21.3 : des essais de plusieurs binaires, ou
# nextest, la demandent ensemble ; 0.21.4 : suites de la relecture) :
# - un verrou de fichier à côté du dossier, jamais effacé (ni par ce
#   script, ni par `--refaire`) : tout ce qui touche au dossier le prend ;
# - sous le verrou, des images déjà finies (`pret`) sont gardées ;
# - sinon, fabrication dans un dossier neuf de `mktemp -d`, puis
#   `<dossier>` devient, par un seul renommage, un lien vers lui : il n'y a
#   jamais d'instant sans `<dossier>`, ni de dossier à moitié fait ou
#   effacé sous un lecteur.
refaire=0
if [[ "${1:-}" == --refaire ]]; then
    refaire=1
    shift
fi
final="${1:-target/ext4-images}"
mkdir -p "$(dirname "$final")"
exec 9>>"$final.verrou"
flock 9
# Les fabrications que `--refaire` a remplacées ne sont effacées qu'ici,
# au lancement suivant, sous le verrou (relecture de la 0.21.4 : un
# lecteur qui avait résolu le lien avant le remplacement lit encore
# l'ancienne). Celle que le lien désigne reste.
current="$(readlink "$final" 2>/dev/null || true)"
for made in "$final".images.* "$final".ancien.*; do
    [[ -e "$made" && "$(basename "$made")" != "$current" ]] && rm -rf "$made"
done
if [[ $refaire == 0 && -f "$final/pret" ]]; then
    echo "images ext4 : $final (déjà faites)"
    exit 0
fi
out="$(mktemp -d "$final.images.XXXXXX")"
trap 'rm -rf "$out"' EXIT
mkdir -p "$out/arbre"

python3 - "$out/arbre" <<'PY'
import os, sys
root = sys.argv[1]
def put(path, data):
    path = os.path.join(root, path)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
put("bonjour.txt", b"bonjour ext4\n")
put("vide", b"")
# Sur le disque d'un autre, un nom en `.~sfs` est un fichier comme un autre.
put("reste.~sfs", b"un fichier comme un autre\n")
put("moyen.txt", bytes((i * 7) % 251 for i in range(100)))
put("dossier/sous/profond.txt", b"au fond\n")
put("gros.bin", bytes((i * 31 + i // 4096) % 256 for i in range(300_000)))
# Fichier creux : un début, un trou d'un mébioctet, une fin.
with open(os.path.join(root, "creux.bin"), "wb") as f:
    f.write(b"debut")
    f.seek(1 << 20)
    f.write(b"fin")
# Fichier morcelé : six morceaux de 16 Kio séparés par autant de trous,
# donc plus d'étendues que l'inode n'en loge (un arbre de profondeur 1).
with open(os.path.join(root, "morcele.bin"), "wb") as f:
    for k in range(6):
        f.seek(k * 32768)
        f.write(bytes((i * 13 + k) % 251 + 1 for i in range(16384)))
os.symlink("bonjour.txt", os.path.join(root, "lien"))
os.symlink("dossier/sous/" + "x" * 80 + "/profond.txt", os.path.join(root, "lien-long"))
os.makedirs(os.path.join(root, "grand"))
for i in range(400):
    put("grand/fichier-%03d.txt" % i, b"%d\n" % i)
# Un nom qui n'est pas de l'UTF-8 : listé par ext4, invisible au protocole.
put(os.fsdecode(b"dossier/\xff-latin"), b"x")
PY

# Dates fixes : deux fabrications donnent les mêmes octets.
find "$out/arbre" -depth -exec touch -h -d '2026-12-13 12:00:00 UTC' {} +

make() {
    name="$1"
    shift
    truncate -s "${size:-16M}" "$out/$name.img"
    E2FSPROGS_FAKE_TIME=1797163200 mke2fs -q -F -t ext4 -L "$name" \
        -U 5a5a5a5a-0000-4000-8000-00000000e4e4 -E hash_seed=5a5a5a5a-0000-4000-8000-00000000e4e5 \
        -d "$out/arbre" "$@" "$out/$name.img"
}
# Graine de somme rangée au superbloc, dite : le défaut varie d'une
# version de mke2fs à l'autre.
make defaut -b 4096 -I 256 -O metadata_csum_seed
# Index des grands dossiers (htree) : `mke2fs -d` range linéairement,
# `e2fsck -D` les indexe.
E2FSPROGS_FAKE_TIME=1797163200 e2fsck -fyD "$out/defaut.img" >/dev/null 2>&1 || [[ $? -le 1 ]]
# Sans graine de somme rangée : la graine se calcule de l'identifiant.
make petit -b 1024 -I 128 -O '^metadata_csum_seed'
make sanssomme -b 4096 -I 256 -O '^metadata_csum,^64bit'
make enligne -b 4096 -I 256 -O inline_data
# Sans genre dans les entrées de dossier (`filetype`).
make sansjournal -b 2048 -I 256 -O '^has_journal,^filetype'
# Pour les essais qui abîment un champ précis sans somme à refaire : données
# en ligne sans sommes ; et 40 Mio à blocs de 1 Kio, 64 bits, sans sommes
# (plus de 32 768 blocs : la plus longue étendue y tient).
make enligne-nue -b 4096 -I 256 -O 'inline_data,^metadata_csum'
size=40M make vaste -b 1024 -I 256 -O '64bit,^metadata_csum'
for image in "$out"/*.img; do
    e2fsck -fn "$image" >/dev/null 2>&1 || {
        echo "image refusée par e2fsck : $image" >&2
        exit 1
    }
done

# Disque d'essai du service `ext4d` : 4 Mio, table GPT faite par `sfdisk`,
# une partition « système de fichiers Linux » à 1 Mio, formatée par
# `mke2fs` à ce décalage. Un petit arbre.
disk="$out/disque"
mkdir -p "$disk/arbre/dossier/sous"
printf 'bonjour ext4\n' >"$disk/arbre/bonjour.txt"
printf 'au fond\n' >"$disk/arbre/dossier/sous/profond.txt"
ln -s bonjour.txt "$disk/arbre/lien"
python3 - "$disk/arbre/creux.bin" <<'PY'
import sys
# Fichier creux : un début, un trou jusqu'à 64 Kio, une fin.
with open(sys.argv[1], "wb") as f:
    f.write(b"debut")
    f.seek(65536)
    f.write(b"fin")
PY
find "$disk/arbre" -depth -exec touch -h -d '2026-12-13 12:00:00 UTC' {} +
offset=1048576
truncate -s 4M "$disk/disque.img"
sfdisk --quiet "$disk/disque.img" <<'TABLE'
label: gpt
label-id: 5A5A5A5A-0000-4000-8000-0000000000D1
start=2048, size=6016, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, uuid=5A5A5A5A-0000-4000-8000-0000000000D2, name=linux
TABLE
E2FSPROGS_FAKE_TIME=1797163200 mke2fs -q -F -t ext4 -b 1024 -L disque \
    -U 5a5a5a5a-0000-4000-8000-00000000e4e6 \
    -E "offset=$offset,hash_seed=5a5a5a5a-0000-4000-8000-00000000e4e5" \
    -d "$disk/arbre" "$disk/disque.img" 3008k
e2fsck -fn "$disk/disque.img?offset=$offset" >/dev/null 2>&1 || {
    echo "disque d'essai refusé par e2fsck" >&2
    exit 1
}
# Le même, tel qu'un système qui n'a pas démonté le volume le laisse : le
# journal est à rejouer (`needs_recovery`). `ext4d` doit le refuser.
cp "$disk/disque.img" "$disk/disque-journal.img"
debugfs -w -R "feature needs_recovery" "$disk/disque-journal.img?offset=$offset" >/dev/null 2>&1
features="$(debugfs -R "stats -h" "$disk/disque-journal.img?offset=$offset" 2>/dev/null || true)"
[[ "$features" == *needs_recovery* ]] || {
    echo "disque-journal.img : needs_recovery non posé" >&2
    exit 1
}
# Le même arbre sur un volume sans sommes de contrôle, puis deux disques
# hostiles qui en dérivent : sans sommes, des valeurs absurdes atteignent
# l'analyseur au lieu d'être écartées par une somme fausse.
cp "$disk/disque.img" "$disk/disque-nu.img"
E2FSPROGS_FAKE_TIME=1797163200 mke2fs -q -F -t ext4 -b 1024 -L disque \
    -O ^metadata_csum \
    -U 5a5a5a5a-0000-4000-8000-00000000e4e6 \
    -E "offset=$offset,hash_seed=5a5a5a5a-0000-4000-8000-00000000e4e5" \
    -d "$disk/arbre" "$disk/disque-nu.img" 3008k
e2fsck -fn "$disk/disque-nu.img?offset=$offset" >/dev/null 2>&1 || {
    echo "disque sans sommes refusé par e2fsck" >&2
    exit 1
}
python3 - "$disk" "$offset" <<'PY'
import struct, sys
disk, part = sys.argv[1], int(sys.argv[2])
good = open(f"{disk}/disque-nu.img", "rb").read()
sb = part + 1024
assert good[sb + 56:sb + 58] == b"\x53\xef", "pas de superbloc ext4"

# Superbloc absurde : la signature reste, les tailles et les comptes
# n'ont plus aucun sens.
bad = bytearray(good)
for at, value in ((0, 0xFFFFFFFF), (4, 0xFFFFFFFF), (20, 0xFFFFFFF0), (32, 1), (40, 0xFFFFFFFF)):
    struct.pack_into("<I", bad, sb + at, value)
struct.pack_into("<H", bad, sb + 88, 0xFFFF)
open(f"{disk}/disque-superbloc.img", "wb").write(bad)

# Inodes absurdes : le superbloc, les groupes et la racine sont justes ;
# chaque objet de l'arbre ment d'une façon différente.
bad = bytearray(good)
block = 1024 << struct.unpack_from("<I", good, sb + 24)[0]
first, per_group = struct.unpack_from("<I", good, sb + 20)[0], struct.unpack_from("<I", good, sb + 40)[0]
size = struct.unpack_from("<H", good, sb + 88)[0]
table = struct.unpack_from("<I", good, part + (first + 1) * block + 8)[0]
spoiled = 0
for ino in range(12, per_group + 1):
    at = part + table * block + (ino - 1) * size
    if struct.unpack_from("<H", good, at)[0] == 0:
        continue
    kind = spoiled % 5
    if kind == 0:  # taille géante
        struct.pack_into("<I", bad, at + 4, 0xFFFFFFFF)
        struct.pack_into("<I", bad, at + 108, 0x7FFFFFFF)
    elif kind == 1:  # en-tête d'étendues : trop d'entrées, trop profond
        struct.pack_into("<HHHH", bad, at + 40, 0xF30A, 0xFFFF, 4, 7)
    elif kind == 2:  # première étendue : longue, hors du volume
        struct.pack_into("<IHHI", bad, at + 52, 0, 0x7FFF, 0xFFFF, 0xFFFFFFFF)
    elif kind == 3:  # tous les drapeaux
        struct.pack_into("<I", bad, at + 32, 0xFFFFFFFF)
    else:  # soixante octets de uns à la place des étendues
        bad[at + 40:at + 100] = b"\xff" * 60
    spoiled += 1
assert spoiled >= 5, f"{spoiled} inodes abîmés seulement"
open(f"{disk}/disque-inodes.img", "wb").write(bad)
PY
touch "$out/pret"
# Mise en place, toujours sous le verrou. Un `<dossier>` réel (fait avant
# la 0.21.4, ou inachevé) est d'abord écarté ; un lien est remplacé par
# renommage, d'un coup ; l'ancienne fabrication reste jusqu'au lancement
# suivant.
link="$(mktemp -u "$final.lien.XXXXXX")"
ln -s "$(basename "$out")" "$link"
if [[ -e "$final" && ! -L "$final" ]]; then
    mv -T "$final" "$(mktemp -u "$final.ancien.XXXXXX")"
fi
mv -T "$link" "$final"
trap - EXIT
echo "images ext4 : $final"
