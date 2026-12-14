#!/usr/bin/env bash
# Fabrique les images ext4 des essais d'`ardoise-ext4` : un arbre source,
# puis une image par variante de fonctionnalités, faites par `mke2fs -d`
# dans des fichiers ordinaires, sans droits d'administrateur. Rien n'est
# versé au dépôt : les images se refont à l'identique à la demande.
#
# Usage : scripts/images-ext4.sh <dossier>   (par défaut target/ext4-images)
# Résultat : <dossier>/arbre (la source, l'oracle des essais) et
# <dossier>/<variante>.img ; <dossier>/pret marque une fabrication finie.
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
put("moyen.txt", bytes((i * 7) % 251 for i in range(100)))
put("dossier/sous/profond.txt", b"au fond\n")
put("gros.bin", bytes((i * 31 + i // 4096) % 256 for i in range(300_000)))
# Fichier creux : un début, un trou d'un mébioctet, une fin.
with open(os.path.join(root, "creux.bin"), "wb") as f:
    f.write(b"debut")
    f.seek(1 << 20)
    f.write(b"fin")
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
    truncate -s 16M "$out/$name.img"
    E2FSPROGS_FAKE_TIME=1797163200 mke2fs -q -F -t ext4 -L "$name" \
        -U 5a5a5a5a-0000-4000-8000-00000000e4e4 -E hash_seed=5a5a5a5a-0000-4000-8000-00000000e4e5 \
        -d "$out/arbre" "$@" "$out/$name.img"
}
make defaut -b 4096 -I 256
# Index des grands dossiers (htree) : `mke2fs -d` range linéairement,
# `e2fsck -D` les indexe.
E2FSPROGS_FAKE_TIME=1797163200 e2fsck -fyD "$out/defaut.img" >/dev/null 2>&1 || [[ $? -le 1 ]]
make petit -b 1024 -I 128
make sanssomme -b 4096 -I 256 -O '^metadata_csum,^64bit'
make enligne -b 4096 -I 256 -O inline_data
make sansjournal -b 2048 -I 256 -O '^has_journal'
for image in "$out"/*.img; do
    e2fsck -fn "$image" >/dev/null 2>&1 || {
        echo "image refusée par e2fsck : $image" >&2
        exit 1
    }
done
touch "$out/pret"
echo "images ext4 : $out"
