#!/usr/bin/env bash
# Porte de qualité d'Ardoise : format, lints, tests, documentation,
# construction sans `std`, fuzzing court, Miri.
# Usage : ./check.sh                    (tout)
#         ./check.sh --no-miri          (sans Miri, pour itérer vite)
#         ./check.sh --miri-only [crate] (Miri seul, d'une crate ou de toutes)
# REQUIRE_MIRI=1 : échec si la chaîne de Miri manque (au lieu de sauter).
# Compilation bornée à 2 tâches par défaut (CARGO_BUILD_JOBS pour changer) ;
# Miri, par les tranches de la CI (MIRI_SLICES), 4 processus à la fois
# (MIRI_JOBS), chaque test plafonné à MIRI_TEST_SECONDS secondes (180 par
# défaut, 60 % des 300 de la CI) et chaque tranche à MIRI_SLICE_SECONDS
# (720 par défaut, 60 % des 20 minutes d'un travail de la CI) ;
# MIRI_SLICE=k/n pour n'en passer qu'une tranche ; fuzzing, FUZZ_SECONDS
# secondes par cible (20 par défaut, 0 pour sauter), FUZZ_JOBS cibles à la
# fois (2 par défaut).
# Sur une machine partagée, lancer dans un cgroup à mémoire plafonnée
# (cœurs réservés, sans swap) : un défaut d'allocation tue alors ce seul
# processus. Le fuzzing tourne en plus sous `ulimit -v` (FUZZ_MEMORY_KIB,
# 2 Gio par défaut) et sous un délai (`timeout`).
set -euo pipefail

cd "$(dirname "$0")"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-2}"

# Chaîne nocturne figée qui porte Miri (la chaîne stable vient de
# `rust-toolchain.toml`).
MIRI_TOOLCHAIN="${MIRI_TOOLCHAIN:-nightly-2026-12-06}"
# Crates passées sous Miri : les bibliothèques (l'outil et le banc de
# fuzzing ne font qu'appeler leur code). Le disque simulé `ardoise-sim`
# n'y passe pas : outil de développement sans `unsafe`, il n'apporte à
# Miri que des copies de blocs déjà couvertes par `ardoise-core`.
MIRI_PACKAGES=(ardoise-format ardoise-core ardoise-proto ardoise-serve ardoise-disk)
# Tranches de chaque crate sous Miri : le même découpage que la matrice de
# l'intégration continue (`.github/workflows/ci.yml`, un travail de 20
# minutes par tranche), vérifié par la porte. Localement, chaque tranche
# tourne comme en CI (MIRI_JOBS=4) et doit finir en
# MIRI_SLICE_SECONDS (720 s, 60 % du délai d'un travail : la CI est plus
# lente que la machine de développement, et d'un passage à l'autre jusqu'à
# 2,7 fois : mesuré en 0.20.1) : la porte échoue avant la CI. Le plafond
# par test suit la même marge (MIRI_TEST_SECONDS, 180 s contre 300).
declare -A MIRI_SLICES=(
    [ardoise-format]=1
    [ardoise-core]=2
    [ardoise-proto]=1
    [ardoise-serve]=3
    [ardoise-disk]=1
)

step() { printf '\n== %s\n' "$*"; }

# En sortant, pour quelque raison que ce soit, la porte arrête les tâches
# qu'elle a lancées (et leur `timeout`, qui relaie à cargo) : aucun test
# orphelin ne continue à occuper les cœurs.
stop_jobs() {
    local p
    for p in $(jobs -p); do
        pkill -TERM -P "$p" 2>/dev/null || true
        kill -TERM "$p" 2>/dev/null || true
    done
}
trap stop_jobs EXIT
trap 'exit 143' TERM INT

# Un fichier de travail relu par la porte : fichier ordinaire (ni lien, ni
# périphérique, ni tube) d'au plus 1 Mio.
regular_bounded() {
    if [[ ! -f "$1" || -L "$1" ]] || (($(stat -c %s "$1") > 1048576)); then
        echo "fichier de travail refusé (pas un fichier ordinaire borné) : $1" >&2
        return 1
    fi
}

MODE="${1:-}"
case "$MODE" in
    "" | --no-miri) ;;
    --miri-only)
        if [[ -n "${2:-}" ]]; then MIRI_PACKAGES=("$2"); fi
        ;;
    *) echo "usage : $0 [--no-miri | --miri-only [crate]]" >&2; exit 2 ;;
esac

if [[ "$MODE" != "--miri-only" ]]; then
    # Taille du moteur d'écriture (dette de la relecture n° 2) : il ne
    # grossit pas sans qu'on le décide. Lignes brutes de `write.rs` et de
    # `commit.rs`, plafond WRITE_LINES_MAX.
    step "taille du moteur d'écriture"
    write_lines="$(cat crates/ardoise-core/src/write.rs crates/ardoise-core/src/commit.rs | wc -l)"
    if ((write_lines > ${WRITE_LINES_MAX:-2600})); then
        echo "moteur d'écriture : $write_lines lignes, plafond ${WRITE_LINES_MAX:-2600}" >&2
        exit 1
    fi
    echo "moteur d'écriture : $write_lines lignes (plafond ${WRITE_LINES_MAX:-2600})"

    # Dépendances git (0.21.2) : `dependances.toml` dit chaque épinglage,
    # vérifié par l'outil de Grès à la révision épinglée.
    step "dépendances git (gres-dependances verifier)"
    scripts/dependances.sh

    step "cargo fmt --check"
    cargo fmt --all -- --check

    step "cargo clippy --all-targets -- -D warnings"
    cargo clippy --workspace --all-targets --all-features -- -D warnings

    step "cargo test"
    cargo test --workspace --all-features

    step "cargo doc (avertissements refusés)"
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --quiet

    # Dans l'espace de travail, l'outil et le banc de fuzzing tirent `std` :
    # seule une construction pour une cible sans `std` prouve que les
    # bibliothèques restent `no_std` + `alloc`.
    step "construction no_std (x86_64-unknown-none)"
    for lib in ardoise-format ardoise-core ardoise-sim ardoise-proto ardoise-serve ardoise-ext4 ardoise-disk; do
        cargo build --quiet -p "$lib" --target x86_64-unknown-none
    done

    # Les services (`services/`, espace de travail à part) dépendent des
    # clones épinglés de Basalte et de Quartz, posés par `scripts/basalte.sh`
    # et `scripts/quartz.sh`. Sans eux, le pas est sauté (REQUIRE_SERVICES=1 :
    # échec). Les scénarios QEMU ne sont pas dans la porte :
    # `scripts/services.sh`, `scripts/essai-fichiers.py`.
    step "services (fmt, clippy pour x86_64-unknown-none, essais d'ardoise-blocs sur l'hôte)"
    if [[ -f target/basalte/Cargo.toml && -f target/quartz/Cargo.toml ]]; then
        # Les essais d'`ardoise-blocs` lisent les images ext4 d'essai.
        [[ -f target/ext4-images/pret ]] || scripts/images-ext4.sh
        cargo fmt --manifest-path services/Cargo.toml -p ardoise-rt -p ardoise-boucle \
            -p ardoise-blocs -p ardoise-disque -p ardoised -p ardoise-witness -p partition-witness \
            -p ext4d -p ext4-witness -p subtree-witness -p subtree-child -p private-witness -p keys-witness -- --check
        # `essai-coupure` exige l'étape où s'arrêter (0.21.2).
        ARDOISE_COUPE_ACTIVATION=construit CARGO_TARGET_DIR="$PWD/target/services" \
            cargo clippy --manifest-path services/Cargo.toml \
            --locked --release --target x86_64-unknown-none --all-features -- -D warnings
        CARGO_TARGET_DIR="$PWD/target/services" cargo clippy --manifest-path services/Cargo.toml \
            --locked --release --target x86_64-unknown-none -- -D warnings
        CARGO_TARGET_DIR="$PWD/target/services" cargo clippy --manifest-path services/Cargo.toml \
            --locked --release -p ardoise-blocs --all-targets -- -D warnings
        CARGO_TARGET_DIR="$PWD/target/services" cargo test --manifest-path services/Cargo.toml \
            --locked --release -p ardoise-blocs
        # Le point d'arrêt des scénarios de coupure n'entre jamais dans un
        # `ardoised` de version (0.21.2) : construit avec `partition` seul,
        # ni la marque d'essai ni le message d'arrêt n'y sont ; construit
        # avec `essai-coupure`, ils y sont (l'essai n'est pas vide).
        scripts/sans-coupure.sh
    elif [[ "${REQUIRE_SERVICES:-0}" == 1 ]]; then
        echo "clone de Basalte ou de Quartz absent (scripts/basalte.sh, scripts/quartz.sh)" >&2
        exit 1
    else
        echo "sauté : clone de Basalte ou de Quartz absent (scripts/basalte.sh, scripts/quartz.sh)"
    fi

    # Aucun code C (décision du 2026-12-11) : ni crate `*-sys`, ni liaison
    # FFI, ni outil de construction de C (`cc`, `cmake`, `bindgen`,
    # `pkg-config`), dépendances de développement et de construction
    # comprises, pour l'hôte et pour la cible sans `std`.
    step "aucun code C dans l'arbre de dépendances"
    host="$(rustc -vV | sed -n 's/^host: //p')"
    for target in "$host" x86_64-unknown-none; do
        bad="$(cargo tree --locked --workspace --all-features -e all --target "$target" \
            --prefix none --format '{p}' | awk '{print $1}' | sort -u |
            grep -E -- '-sys$|^(cc|cmake|bindgen|pkg-config|libc|vcpkg|openssl|autocfg-c)$' || true)"
        if [[ -n "$bad" ]]; then
            echo "code C ou FFI dans l'arbre pour $target : $bad" >&2
            exit 1
        fi
    done

    # Lecture indépendante : un lecteur Python écrit d'après la seule
    # spécification doit tirer de l'image de référence la liste versée.
    step "lecteur indépendant (outils/lire.py)"
    python3 -I outils/lire.py tests/vecteurs/reference.img |
        cmp -s - tests/vecteurs/reference.txt || {
        echo "outils/lire.py ne lit pas l'image de référence comme Ardoise" >&2
        exit 1
    }
    # …et un corpus d'images mutées (champs et greffes, sommes recalculées) :
    # jamais plus indulgent qu'Ardoise, identique sur tout volume sain.
    step "lecteur indépendant : corpus d'images mutées"
    rm -rf target/corpus
    corpus_images="${CORPUS_IMAGES:-300}"
    cargo run --release --quiet -p ardoise-fuzz --bin ardoise-corpus -- \
        target/corpus "$corpus_images"
    # Autant d'images et de verdicts que demandé, tous relus.
    for ext in img txt; do
        n="$(find target/corpus -name "*.$ext" | wc -l)"
        if ((n != corpus_images)); then
            echo "corpus : $n fichiers .$ext pour $corpus_images images" >&2
            exit 1
        fi
    done
    corpus_out="$(python3 -I outils/lire.py --corpus target/corpus)"
    echo "$corpus_out"
    grep -q "^corpus : $corpus_images images, 0 désaccords" <<<"$corpus_out" || {
        echo "corpus : toutes les images n'ont pas été relues" >&2
        exit 1
    }

    # Fuzzing maison, déterministe : chaque cible tourne FUZZ_SECONDS
    # secondes, FUZZ_JOBS à la fois ; un échec affiche la graine du cas et
    # la commande qui le rejoue.
    if [[ -f crates/ardoise-fuzz/src/main.rs && "${FUZZ_SECONDS:-20}" != "0" ]]; then
        step "fuzzing : ${FUZZ_SECONDS:-20} s par cible"
        cargo build --release --quiet -p ardoise-fuzz --bin ardoise-fuzz
        fuzz_jobs="${FUZZ_JOBS:-2}"
        status=0
        fuzz_targets="$(target/release/ardoise-fuzz --list)"
        if [[ -z "$fuzz_targets" ]]; then
            echo "fuzzing : aucune cible listée" >&2
            exit 1
        fi
        # Chaque cible réussie laisse un fichier : un code perdu (deux
        # cibles finies ensemble, un seul `wait -n`) ne passe pas pour vert.
        fuzz_work="target/fuzz-check"
        rm -rf "$fuzz_work"
        mkdir -p "$fuzz_work"
        while IFS= read -r target; do
            while (($(jobs -rp | wc -l) >= fuzz_jobs)); do
                wait -n || status=1
            done
            (
                ulimit -v "${FUZZ_MEMORY_KIB:-2097152}"
                timeout "$((${FUZZ_SECONDS:-20} + 120))" \
                    target/release/ardoise-fuzz "$target" --seconds "${FUZZ_SECONDS:-20}" &&
                    : >"$fuzz_work/$target.ok"
            ) &
        done <<<"$fuzz_targets"
        wait
        fuzz_expected="$(wc -l <<<"$fuzz_targets")"
        fuzz_done="$(find "$fuzz_work" -maxdepth 1 -type f -name '*.ok' | wc -l)"
        if ((status != 0 || fuzz_done != fuzz_expected)); then
            echo "fuzzing : $fuzz_done cibles réussies sur $fuzz_expected" >&2
            exit 1
        fi
        echo "fuzzing : $fuzz_done cibles réussies sur $fuzz_expected"
    fi
fi

# Miri interprète sur un seul fil : chaque test passe dans son propre
# processus, MIRI_JOBS à la fois, après une compilation commune ; un test
# qui dépasse MIRI_TEST_SECONDS échoue.
miri() {
    export MIRIFLAGS="${MIRIFLAGS:-}"
    local cargo=(cargo "+${MIRI_TOOLCHAIN}" miri test --quiet --all-features)
    local jobs="${MIRI_JOBS:-4}" limit="${MIRI_TEST_SECONDS:-180}"
    local dir pkg t name target
    # Journaux sous target/ (et non sous /tmp) : ils restent lisibles après
    # la fin, jusqu'au passage suivant, même après un redémarrage.
    local work="${MIRI_WORK:-target/miri-check}"
    rm -rf "$work"
    mkdir -p "$work"
    : >"$work/list"
    : >"$work/times"
    for pkg in "${MIRI_PACKAGES[@]}"; do
        "${cargo[@]}" -p "$pkg" --no-run
    done
    # Liste des tests : paquet, cible, nom.
    for pkg in "${MIRI_PACKAGES[@]}"; do
        dir="crates/$pkg/"
        local targets=()
        [[ -f "${dir}src/lib.rs" ]] && targets+=("--lib")
        for t in "${dir}"tests/*.rs; do
            [[ -f "$t" ]] && targets+=("--test=$(basename "$t" .rs)")
        done
        for target in "${targets[@]}"; do
            # Une liste qui échoue ou qui est vide fait échouer la porte :
            # jamais moins de tests que n'en compte la cible.
            local listed
            listed="$("${cargo[@]}" -p "$pkg" "$target" -- --list --format terse)" || {
                echo "Miri : liste des tests de $pkg $target impossible" >&2
                return 1
            }
            listed="$(printf '%s\n' "$listed" | sed -n 's/: test$//p')"
            if [[ -z "$listed" ]]; then
                # Une bibliothèque peut n'avoir aucun test unitaire ; un
                # fichier de tests, jamais.
                [[ "$target" == "--lib" ]] && continue
                echo "Miri : aucun test listé pour $pkg $target" >&2
                return 1
            fi
            printf '%s\n' "$listed" | while IFS= read -r name; do
                printf '%s\t%s\t%s\n' "$pkg" "$target" "$name"
            done >>"$work/list"
        done
    done
    run_one() {
        local start=$SECONDS log
        log="$work/$(printf '%s' "$1$2$3" | tr -c 'A-Za-z0-9_' '_').log"
        # Réussi seulement si le test a tourné (ou est ignoré sous Miri, ce
        # qu'il dit) et que le journal le montre : un code 0 sans résultat
        # (disque plein, filtre qui ne trouve rien) est un échec.
        if timeout "$limit" "${cargo[@]}" -p "$1" "$2" -- --exact "$3" >"$log" 2>&1 &&
            grep -Eq 'test result: ok\. (1 passed|0 passed; 0 failed; 1 ignored)' "$log"; then
            echo "$((SECONDS - start)) s  $1 $2 $3" >>"$work/times"
        else
            echo "$1 $2 $3" >>"$work/failed"
        fi
    }
    : >"$work/failed"
    regular_bounded "$work/list" || return 1
    # MIRI_SLICE=k/n : seulement la k-ième tranche sur n (un test sur n, à
    # partir du k-ième), pour partager une crate entre plusieurs travaux de
    # l'intégration continue ; les n tranches couvrent toute la liste.
    if [[ -n "${MIRI_SLICE:-}" ]]; then
        local k n
        if [[ ! "$MIRI_SLICE" =~ ^([1-9][0-9]*)/([1-9][0-9]*)$ ]] ||
            ((BASH_REMATCH[1] > BASH_REMATCH[2])); then
            echo "MIRI_SLICE attend k/n avec 1 ≤ k ≤ n : $MIRI_SLICE" >&2
            return 1
        fi
        k="${BASH_REMATCH[1]}" n="${BASH_REMATCH[2]}"
        awk -v k="$k" -v n="$n" '(NR - 1) % n == k - 1' "$work/list" >"$work/slice"
        mv "$work/slice" "$work/list"
        echo "Miri : tranche $k sur $n"
    fi
    if [[ ! -s "$work/list" ]]; then
        echo "Miri : aucun test listé" >&2
        return 1
    fi
    echo "$(wc -l <"$work/list") tests sous Miri, $jobs à la fois, $limit s au plus chacun"
    while IFS=$'\t' read -r pkg target name; do
        while (($(jobs -rp | wc -l) >= jobs)); do
            wait -n || true
        done
        run_one "$pkg" "$target" "$name" &
    done <"$work/list"
    wait
    # Les fichiers de travail relus doivent être des fichiers ordinaires de
    # taille bornée : un lien vers un périphérique (`/dev/full`, `/dev/zero`)
    # se lirait sans fin.
    for f in list times failed; do
        regular_bounded "$work/$f" || return 1
    done
    echo "Les plus lents :"
    # sed lit toute l'entrée : avec head, sort pourrait mourir de SIGPIPE et
    # pipefail ferait échouer le script alors que tout est vert. L'entrée
    # est bornée deux fois (vérifiée ci-dessus, et `head -c`).
    head -c 1048576 "$work/times" | sort -rn | sed -n 1,8p
    # Chaque test listé a un résultat écrit, réussi ou en échec : un
    # résultat perdu (écriture refusée, processus tué) fait échouer.
    local expected done_ok done_bad=0
    expected="$(wc -l <"$work/list")"
    done_ok="$(wc -l <"$work/times")"
    done_bad="$(wc -l <"$work/failed")"
    if ((expected == 0 || done_ok + done_bad != expected)); then
        echo "Miri : $expected tests listés, $done_ok réussis et $done_bad en échec : résultats manquants" >&2
        return 1
    fi
    echo "Miri : $done_ok tests sur $expected réussis"
    if [[ -s "$work/failed" ]]; then
        echo "Échecs sous Miri (ou plafond de durée dépassé) :" >&2
        while IFS= read -r f; do
            echo "--- $f" >&2
            tail -n 40 "$work/$(printf '%s' "${f// /}" | tr -c 'A-Za-z0-9_' '_').log" >&2 || true
        done <"$work/failed"
        return 1
    fi
}

# `ardoise-proto` comme dépendance de `std` (exigence A16 de Pyrite) : sur
# la chaîne nocturne de Miri, avec ses sources (`rust-src`).
if [[ "$MODE" == "" ]]; then
    if cargo "+${MIRI_TOOLCHAIN}" miri --version >/dev/null 2>&1; then
        step "ardoise-proto comme dépendance de std (scripts/std-dep.sh)"
        MIRI_TOOLCHAIN="$MIRI_TOOLCHAIN" scripts/std-dep.sh
    elif [[ "${REQUIRE_MIRI:-0}" == "1" ]]; then
        echo "chaîne ${MIRI_TOOLCHAIN} absente : ardoise-proto non vérifiée comme dépendance de std" >&2
        exit 1
    else
        step "chaîne ${MIRI_TOOLCHAIN} absente : dépendance de std non vérifiée"
    fi
fi

# Le découpage de la porte est celui de la CI : chaque ligne
# `{ crate: …, slice: k/n }` de la matrice, et rien d'autre.
miri_matrix_agrees() {
    local want got pkg k
    want="$(for pkg in "${!MIRI_SLICES[@]}"; do
        for ((k = 1; k <= MIRI_SLICES[$pkg]; k++)); do
            echo "$pkg $k/${MIRI_SLICES[$pkg]}"
        done
    done | sort)"
    got="$(sed -n 's/^ *- { crate: \([a-z-]*\), slice: \([0-9]*\/[0-9]*\) }$/\1 \2/p' \
        .github/workflows/ci.yml | sort)"
    if [[ "$want" != "$got" ]]; then
        echo "Tranches Miri de check.sh et matrice de ci.yml en désaccord :" >&2
        diff <(echo "$want") <(echo "$got") >&2 || true
        return 1
    fi
    for pkg in "${MIRI_PACKAGES[@]}"; do
        [[ -n "${MIRI_SLICES[$pkg]:-}" ]] || {
            echo "Miri : $pkg sans tranches" >&2
            return 1
        }
    done
}

# Une tranche, chronométrée : au-delà de MIRI_SLICE_SECONDS, échec.
miri_timed() {
    local start=$SECONDS budget="${MIRI_SLICE_SECONDS:-720}" took
    miri || return 1
    took=$((SECONDS - start))
    echo "Miri : tranche ${MIRI_SLICE:-1/1} de ${MIRI_PACKAGES[*]} en $took s (au plus $budget s)"
    if ((took > budget)); then
        echo "Miri : tranche ${MIRI_SLICE:-1/1} de ${MIRI_PACKAGES[*]} trop longue ($took s > $budget s) : la CI l'annulerait" >&2
        return 1
    fi
}

# Toutes les tranches demandées, l'une après l'autre ; une tranche imposée
# (MIRI_SLICE, en CI) tourne seule.
miri_slices() {
    local all=("${MIRI_PACKAGES[@]}") pkg k n
    miri_matrix_agrees || return 1
    if [[ -n "${MIRI_SLICE:-}" ]]; then
        miri_timed
        return
    fi
    for pkg in "${all[@]}"; do
        n="${MIRI_SLICES[$pkg]}"
        for ((k = 1; k <= n; k++)); do
            (
                MIRI_PACKAGES=("$pkg")
                MIRI_SLICE="$k/$n"
                MIRI_WORK="target/miri-check/$pkg-$k-$n"
                miri_timed
            ) || return 1
        done
    done
}

if [[ "$MODE" == "--no-miri" ]]; then
    step "Miri sauté (--no-miri)"
elif cargo "+${MIRI_TOOLCHAIN}" miri --version >/dev/null 2>&1; then
    step "cargo +${MIRI_TOOLCHAIN} miri test (un processus par test, par tranches de la CI)"
    miri_slices
elif [[ "${REQUIRE_MIRI:-0}" == "1" || "$MODE" == "--miri-only" ]]; then
    echo "Miri absent pour ${MIRI_TOOLCHAIN} alors qu'il est exigé" >&2
    exit 1
else
    step "Miri absent pour ${MIRI_TOOLCHAIN} : étape sautée"
fi

step "check.sh : tout est vert"
