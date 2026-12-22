#!/usr/bin/env bash
# Construit les services d'Ardoise contre le Basalte épinglé et assemble
# une partition de démarrage par manifeste de `services/manifests/`.
#
# Usage : scripts/services.sh <manifeste sans extension> [fonctionnalité…]
#   scripts/services.sh fichiers
#   scripts/services.sh fichiers ardoised/essai-mort
#   scripts/services.sh disque          (pilote NVMe et relais de Quartz, ext4d)
#   scripts/services.sh disque-mort     (le pilote meurt pendant une lecture)
#   scripts/services.sh disque-panique  (ext4d panique une fois, fenêtre tenue)
#   scripts/services.sh disque-hostile  (témoin qui admet tout refus typé)
#   scripts/services.sh partition       (ardoised sur la partition d'essai,
#                                        relais d'écriture de Quartz)
#   scripts/services.sh sous-arbre      (un enfant qui ne tient qu'une
#                                        poignée dérivée bornée à Documents)
#   scripts/services.sh prive           (dossiers privés : ardoised construit
#                                        avec une table des clients)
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
quartz_programs=()
quartz_features=""
manifest_name="$name"
case "$name" in
    fichiers) programs=(ardoised ardoise-witness) ;;
    # Le témoin des poignées dérivées et l'enfant qu'il lance, de l'image
    # de démarrage (absent du manifeste).
    sous-arbre) programs=(ardoised subtree-witness subtree-child) ;;
    # La table des clients d'`ardoised`, d'après les rangs du manifeste ;
    # le témoin tient les trois rôles.
    prive)
        programs=(ardoised private-witness)
        export ARDOISE_CLIENTS="1:bureau:partage:1G/100000;2:reseau:prive:256K/8:.reseau"
        ;;
    disque | disque-mort | disque-panique | disque-hostile)
        # Le même manifeste ; `disque-mort` : pilote NVMe de Quartz qui
        # meurt une fois en lisant le dernier secteur, qu'`ext4d` lit alors
        # exprès ; `disque-panique` : `ext4d` panique dans sa première vie,
        # sa fenêtre tenue par le relais ; `disque-hostile` : témoin qui
        # demande tout et admet tout refus typé.
        manifest_name=disque
        programs=(ext4d ext4-witness)
        quartz_programs=(quartz-devmgr quartz-nvmed quartz-diskd)
        if [[ "$name" == disque-mort ]]; then
            quartz_features="quartz-nvmed/essai-mort"
            features="ext4d/essai-mort"
        fi
        [[ "$name" == disque-panique ]] && features="ext4d/essai-panique"
        [[ "$name" == disque-hostile ]] && features="ext4-witness/essai-hostile"
        [[ -f target/ext4-images/pret ]] || scripts/images-ext4.sh
        ;;
    chiffre)
        programs=(ardoised keys-witness)
        features="ardoised/partition"
        quartz_programs=(quartz-devmgr quartz-nvmed quartz-partd)
        quartz_features="quartz-nvmed/ecriture"
        export ARDOISE_CLIENTS="4:bureau:prive+cles:1M/64"
        ;;
    partition | partition-etrangere | partition-autre-type)
        # Le même manifeste, trois disques (scripts/essai-fichiers.py) :
        # partition d'essai vierge, partition d'essai qui porte un volume
        # ext4, partition au bon identifiant mais d'un autre type. Le pilote
        # NVMe de Quartz est construit avec `ecriture` : seul son relais
        # d'écriture, borné à la partition, l'appelle pour écrire.
        manifest_name=partition
        programs=(ardoised partition-witness)
        features="ardoised/partition"
        quartz_programs=(quartz-devmgr quartz-nvmed quartz-partd)
        quartz_features="quartz-nvmed/ecriture"
        ;;
    *)
        echo "manifeste sans liste de programmes : $name" >&2
        exit 1
        ;;
esac
manifest="$root/services/manifests/$manifest_name.silex"
[[ -f "$manifest" ]] || {
    echo "$manifest absent" >&2
    exit 1
}
packages=()
image_programs=()
for program in "${programs[@]}"; do
    packages+=(-p "$program")
    image_programs+=(--program "$program=$root/target/services/x86_64-unknown-none/release/$program")
done
scripts/basalte.sh
# `quartz-wire` (protocole des blocs) vient du clone épinglé de Quartz.
scripts/quartz.sh
out="$root/target/services"

# Les services : exécutables indépendants de la position, chaque segment
# au début d'une page, comme Basalte construit les siens.
sep=$'\x1f'
# Les moteurs logiciels d'Onyx (services/.cargo/config.toml) : la variable
# ci-dessous remplace la configuration, ils y sont donc répétés.
soft="--cfg${sep}poly1305_backend=\"soft\"${sep}--cfg${sep}chacha20_backend=\"soft\"${sep}--cfg${sep}sha2_backend=\"soft\""
CARGO_TARGET_DIR="$out" \
    CARGO_ENCODED_RUSTFLAGS="-C${sep}relocation-model=pie${sep}-C${sep}link-arg=-zseparate-loadable-segments${sep}${soft}" \
    cargo build --manifest-path services/Cargo.toml --locked --release \
    --target x86_64-unknown-none "${packages[@]}" \
    ${features:+--features "$features"}

if ((${#quartz_programs[@]})); then
    # Les services de Quartz, du même clone épinglé, contre le même noyau :
    # leur espace de travail cherche Basalte dans `target/basalte` de leur
    # dépôt, qui devient un lien vers le nôtre. Le Basalte d'Ardoise est
    # celui qu'épingle Quartz ou l'un de ses descendants (l'ABI de Basalte
    # s'enrichit sans rien retirer) : jamais un plus ancien, ni une autre
    # branche.
    quartz_basalte="$(tr -d '[:space:]' <target/quartz/basalte.rev)"
    git -C target/basalte merge-base --is-ancestor "$quartz_basalte" HEAD 2>/dev/null || {
        echo "basalte.rev ne descend pas du Basalte qu'épingle Quartz ($quartz_basalte)" >&2
        exit 1
    }
    mkdir -p target/quartz/target
    ln -sfn ../../basalte target/quartz/target/basalte
    # Un Basalte plus récent que celui de Quartz change la version de ses
    # crates : le verrou du clone (jamais celui du dépôt de Quartz) est
    # remis à jour hors ligne, ses dépendances étant toutes par chemin.
    cargo metadata --offline --format-version 1 \
        --manifest-path target/quartz/services/Cargo.toml >/dev/null
    quartz_packages=()
    for program in "${quartz_programs[@]}"; do
        quartz_packages+=(-p "$program")
        image_programs+=(--program "$program=$root/target/quartz-services/x86_64-unknown-none/release/$program")
    done
    CARGO_TARGET_DIR="$root/target/quartz-services" \
        CARGO_ENCODED_RUSTFLAGS="-C${sep}relocation-model=pie${sep}-C${sep}link-arg=-zseparate-loadable-segments" \
        cargo build --manifest-path target/quartz/services/Cargo.toml --locked --release \
        --target x86_64-unknown-none "${quartz_packages[@]}" \
        ${quartz_features:+--features "$quartz_features"}
fi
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
