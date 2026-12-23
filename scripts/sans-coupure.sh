#!/usr/bin/env bash
# Prouve que le point d'arrêt des scénarios de coupure (fonction
# `essai-coupure` d'`ardoised`, 0.21.2) n'entre jamais dans un `ardoised`
# de version : construit avec `partition` seul, le binaire ne contient ni
# la marque `ARDOISE-TEST-BUILD` ni le message d'arrêt ; construit avec
# `essai-coupure`, il les contient (sans quoi l'essai ne prouverait rien).
# Dossier de construction à part (target/sans-coupure) : les binaires des
# scénarios ne sont pas touchés. Demande les clones de Basalte et Quartz.
set -euo pipefail
cd "$(dirname "$0")/.."
out="$PWD/target/sans-coupure"
bin="$out/x86_64-unknown-none/release/ardoised"
mark="ARDOISE-TEST-BUILD: ardoised essai-coupure"
stop="stopped after this activation step"

build() {
    CARGO_TARGET_DIR="$out" cargo build -q --manifest-path services/Cargo.toml --locked \
        --release --target x86_64-unknown-none -p ardoised --features "$1"
}

build partition
for needle in "$mark" "$stop"; do
    if grep -qaF "$needle" "$bin"; then
        echo "ardoised de version : « $needle » présent" >&2
        exit 1
    fi
done
grep -qaF "activation step" "$bin" || {
    echo "ardoised de version : journal des étapes de l'activation absent" >&2
    exit 1
}
ARDOISE_COUPE_ACTIVATION=construit build essai-coupure
for needle in "$mark" "$stop"; do
    grep -qaF "$needle" "$bin" || {
        echo "ardoised d'essai : « $needle » absent, l'essai ne prouve rien" >&2
        exit 1
    }
done
echo "point d'arrêt d'essai absent de l'ardoised de version, présent dans celui d'essai"
