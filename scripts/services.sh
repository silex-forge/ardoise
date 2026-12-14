#!/usr/bin/env bash
# Construit les services d'Ardoise contre le Basalte épinglé et assemble
# une partition de démarrage par manifeste de `services/manifests/`.
#
# Usage : scripts/services.sh <manifeste sans extension> [fonctionnalité…]
#   scripts/services.sh fichiers
#   scripts/services.sh fichiers ardoised/essai-mort
#   scripts/services.sh ext4
#   scripts/services.sh ext4 ext4d/essai-journal
# Une fonctionnalité se nomme avec son paquet. Résultat :
# target/essai/<manifeste>/esp (chargeur, noyau, image).
#
# L'image et la partition sont faites par les commandes de Basalte
# (`cargo xtask image`, `cargo xtask esp`), dans le clone épinglé : `init`
# et le noyau viennent de la même révision que `basalte-sys`.
#
# Commande lourde : sur une machine partagée, à lancer sous un plafond de
# mémoire.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"

name="${1:?usage : scripts/services.sh <manifeste> [fonctionnalité…]}"
shift
features="$*"
manifest="$root/services/manifests/$name.silex"
[[ -f "$manifest" ]] || {
    echo "$manifest absent" >&2
    exit 1
}

# Les programmes de chaque manifeste.
case "$name" in
    fichiers) programs=(ardoised ardoise-witness) ;;
    ext4)
        programs=(ext4d ext4-witness)
        # `ext4d` embarque son disque d'essai.
        [[ -f target/ext4-images/pret ]] || scripts/images-ext4.sh
        ;;
    *)
        echo "manifeste sans liste de programmes : $name" >&2
        exit 1
        ;;
esac
packages=()
image_programs=()
for program in "${programs[@]}"; do
    packages+=(-p "$program")
    image_programs+=(--program "$program=$root/target/services/x86_64-unknown-none/release/$program")
done

scripts/basalte.sh
out="$root/target/services"

# Les services : exécutables indépendants de la position, chaque segment
# au début d'une page, comme Basalte construit les siens.
sep=$'\x1f'
CARGO_TARGET_DIR="$out" \
    CARGO_ENCODED_RUSTFLAGS="-C${sep}relocation-model=pie${sep}-C${sep}link-arg=-zseparate-loadable-segments" \
    cargo build --manifest-path services/Cargo.toml --locked --release \
    --target x86_64-unknown-none "${packages[@]}" \
    ${features:+--features "$features"}

work="$root/target/essai/$name"
rm -rf "$work/esp"
mkdir -p "$work/esp"
(
    cd target/basalte
    cargo xtask image --manifest "$manifest" "${image_programs[@]}" \
        --out "$work/boot.img"
    # Noyau livré, sans appels de développement : les services écrivent
    # par leur journal (`caps = [log]`), comme dans une clé de Silex.
    cargo xtask esp --loader target/run/esp/EFI/BOOT/BOOTX64.EFI \
        --image "$work/boot.img" --out "$work/esp"
)
echo "partition de démarrage : $work/esp"
