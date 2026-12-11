#!/usr/bin/env bash
# Campagne de mutations d'une crate : `scripts/mutations.sh ardoise-format`.
# Mémoire virtuelle plafonnée (MUTANTS_MEMORY_KIB, 3 Gio par défaut) : un
# mutant qui retire une borne d'allocation échoue vite par une erreur
# d'allocation au lieu d'épuiser la machine ; délai par mutant
# (MUTANTS_TIMEOUT, 300 s). Reprenable : `--in-diff` ou `--iterate` de
# cargo-mutants relancent seulement ce qui reste.
set -euo pipefail
cd "$(dirname "$0")/.."
crate="${1:?crate}"
shift
ulimit -v "${MUTANTS_MEMORY_KIB:-3145728}"
# Copies de travail de cargo-mutants : dans target/, pas dans le /tmp de la
# machine.
export TMPDIR="${MUTANTS_TMPDIR:-$PWD/target/mutants-tmp}"
mkdir -p "$TMPDIR"
exec cargo mutants -p "$crate" -j "${MUTANTS_JOBS:-2}" \
    --timeout "${MUTANTS_TIMEOUT:-300}" --output "${MUTANTS_OUTPUT:-target/mutants-$crate}" "$@"
