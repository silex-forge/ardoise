#!/usr/bin/env bash
# Vérifie `dependances.toml` par l'outil de Grès, `gres-dependances
# verifier` : chaque épinglage git d'Ardoise (Cargo.toml, Cargo.lock,
# basalte.rev, quartz.rev) dit le SHA du manifeste, et rien n'est épinglé
# sans y être déclaré.
#
# L'outil est construit depuis Grès à la révision que le manifeste épingle
# (entrée `gres`), dans target/gres : la porte vérifie avec l'outil de la
# version qu'Ardoise lie. Source du clone : ARDOISE_GRES_SOURCE, sinon le
# dépôt frère `../gres`, sinon le dépôt public. Le dépôt source n'est
# jamais modifié.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"

# SHA de l'entrée `nom = "gres"` (la ligne `sha` qui la suit).
rev="$(awk '/^nom = "gres"$/ { g = 1 } g && /^sha = / { print $3; exit }' dependances.toml)"
rev="${rev//\"/}"
[[ "$rev" =~ ^[0-9a-f]{40}$ ]] || {
    echo "dependances.toml : SHA de Grès illisible" >&2
    exit 1
}
source="${ARDOISE_GRES_SOURCE:-}"
if [[ -z "$source" ]]; then
    if [[ -d ../gres/.git ]]; then
        source="$root/../gres"
    else
        source="https://github.com/silex-forge/gres.git"
    fi
fi
clone=target/gres
if [[ ! -d "$clone/.git" ]]; then
    mkdir -p target
    git clone -q "$source" "$clone"
fi
if [[ "$(git -C "$clone" rev-parse HEAD)" != "$rev" ]]; then
    git -C "$clone" fetch -q "$source"
    git -C "$clone" checkout -q --detach "$rev"
fi
tool="$clone/target/release/gres-dependances"
if [[ ! -x "$tool" || ! -f "$clone/target/outil.rev" || "$(cat "$clone/target/outil.rev")" != "$rev" ]]; then
    (cd "$clone" && cargo build -q --locked --release -p gres-dependances)
    echo "$rev" >"$clone/target/outil.rev"
fi
"$tool" verifier --depot "$root"
