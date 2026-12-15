#!/usr/bin/env bash
# Fabrique les images ext4 des essais d'`ardoise-ext4` : un arbre source,
# puis une image par variante de fonctionnalités, faites par `mke2fs -d`
# dans des fichiers ordinaires, sans droits d'administrateur. Rien n'est
# versé au dépôt : les images se refont à l'identique à la demande.
#
# Usage : scripts/images-ext4.sh <dossier>   (par défaut target/ext4-images)
# Résultat : <dossier>/arbre (la source, l'oracle des essais),
# <dossier>/<variante>.img, et <dossier>/disque/ (disque à table GPT du
# service `ext4d`, sain et à journal à rejouer) ; <dossier>/pret marque une
# fabrication finie. Outils : e2fsprogs, util-linux (sfdisk), python3.
set -euo pipefail
cd "$(dirname "$0")/.."
out="${1:-target/ext4-images}"
rm -rf "$out"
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
# `mke2fs` à ce décalage. Un petit arbre : le binaire du service l'embarque.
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
touch "$out/pret"
echo "images ext4 : $out"
