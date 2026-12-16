#!/usr/bin/env bash
# Pose dans `target/quartz` le clone de Quartz à la révision de
# `quartz.rev` : `services/blocs` y prend `quartz-wire` (le protocole des
# blocs). Rien n'y est construit.
#
# Source : `ARDOISE_QUARTZ_SOURCE`, sinon le dépôt voisin `../quartz` s'il
# existe (jamais modifié : on le clone), sinon GitHub.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"

rev="$(tr -d '[:space:]' <quartz.rev)"
[[ "$rev" =~ ^[0-9a-f]{40}$ ]] || {
    echo "quartz.rev : 40 chiffres hexadécimaux attendus" >&2
    exit 1
}
source="${ARDOISE_QUARTZ_SOURCE:-}"
if [[ -z "$source" ]]; then
    if [[ -d ../quartz/.git ]]; then
        source="$root/../quartz"
    else
        source="https://github.com/silex-forge/quartz.git"
    fi
fi
clone=target/quartz
if [[ ! -d "$clone/.git" ]]; then
    mkdir -p target
    git clone -q "$source" "$clone"
fi
if [[ "$(git -C "$clone" rev-parse HEAD)" != "$rev" ]]; then
    # Le verrou des services du clone a pu être remis à jour par
    # `scripts/services.sh` : rendu tel que Quartz l'a écrit.
    git -C "$clone" checkout -q -- .
    git -C "$clone" fetch -q "$source"
    git -C "$clone" checkout -q --detach "$rev"
fi
echo "Quartz $rev : target/quartz"
