#!/usr/bin/env bash
# `ardoise-proto` construit comme dépendance de `std` (exigence A16 de
# Pyrite : `std::fs` de Silex parle le protocole `SFS1`), sous sa
# fonctionnalité `rustc-dep-of-std`.
#
# Un espace de travail jetable (`target/std-dep-check`) reproduit ce que
# fait la construction de `std` : `rustc-std-workspace-core` pris dans les
# sources de la chaîne nocturne de Miri (`core` compilé depuis ses sources,
# aucune bibliothèque précompilée pour `x86_64-unknown-none` dans cette
# chaîne), et un programme `no_main` qui définit lui-même `_start` et son
# gestionnaire de panique. Une crate qui nommerait `std`, ou un `core`
# autre que celui de la dépendance, ne s'y construirait pas.
#
# Même procédé que `cargo xtask std-dep` de Basalte (0.11.0).
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"
toolchain="${MIRI_TOOLCHAIN:-nightly-2026-12-06}"

sysroot="$(env -u RUSTUP_TOOLCHAIN rustc "+$toolchain" --print sysroot)"
library="$sysroot/lib/rustlib/src/rust/library"
if [[ ! -d "$library/rustc-std-workspace-core" ]]; then
    echo "sources de la chaîne absentes ($library) : rustup component add rust-src --toolchain $toolchain" >&2
    exit 1
fi

dir="$root/target/std-dep-check"
mkdir -p "$dir"
cat >"$dir/Cargo.toml" <<EOF
[package]
name = "std-dep-check"
version = "0.0.0"
edition = "2024"
publish = false

[[bin]]
name = "std-dep-check"
path = "main.rs"
test = false

[dependencies]
core = { version = "1.0.0", package = "rustc-std-workspace-core" }
ardoise-proto = { path = "$root/crates/ardoise-proto", features = ["rustc-dep-of-std"] }

[patch.crates-io]
rustc-std-workspace-core = { path = "$library/rustc-std-workspace-core" }

[profile.dev]
panic = "abort"

[workspace]
EOF
cat >"$dir/main.rs" <<'EOF'
#![no_std]
#![no_main]

core::arch::global_asm!(".globl _start", "_start:", "call {entry}", entry = sym entry);

extern "C" fn entry() -> ! {
    let valid = ardoise_proto::valid_path(b"a/b");
    loop {
        core::hint::black_box(valid);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
EOF
(
    cd "$dir"
    env -u RUSTUP_TOOLCHAIN -u CARGO_TARGET_DIR cargo "+$toolchain" build --quiet \
        --target x86_64-unknown-none --target-dir "$dir/target" </dev/null
) || {
    echo "ardoise-proto non construite comme dépendance de std" >&2
    exit 1
}
echo "std-dep : ardoise-proto construite comme dépendance de std"
