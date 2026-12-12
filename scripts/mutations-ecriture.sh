#!/usr/bin/env bash
# Campagne de mutations du code d'écriture d'ardoise-core :
#   scripts/mutations-ecriture.sh <nom> <fichier.rs>... [-- options de cargo-mutants]
#   scripts/mutations-ecriture.sh validation commit.rs scrub.rs tree.rs
# Exception à la règle « seuls les tests de la crate mutée comptent » : le
# modèle de référence et la campagne de coupures, qui jugent l'écriture,
# vivent dans ardoise-sim (qui dépend du cœur) ; les mutants sont donc jugés
# par les tests d'ardoise-core ET d'ardoise-sim. La suite de coupures tirée
# au hasard (échantillonnée, la plus lente) est sautée ; l'énumération
# complète et les échecs injectés restent.
set -euo pipefail
cd "$(dirname "$0")/.."
name="${1:?nom de la campagne}"
shift
files=()
while (($#)) && [[ "$1" != "--" ]]; do
    files+=(--file "crates/ardoise-core/src/$1")
    shift
done
(($#)) && shift
MUTANTS_OUTPUT="target/mutants-$name" exec scripts/mutations.sh ardoise-core \
    "${files[@]}" --test-package ardoise-core --test-package ardoise-sim "$@" \
    -- -- --skip random_sequences_survive_power_cuts
