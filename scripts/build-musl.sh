#!/usr/bin/env bash
# Build ovvc-server for a static musl target.
#
# The server has no C dependencies: libp2p-noise is the vendored pure-Rust
# resolver and nothing here pulls ring. Only the Rust target and the linker
# flag are needed.
#
# Usage:
#   scripts/build-musl.sh
#   OVVC_MUSL_TARGET=aarch64-unknown-linux-musl scripts/build-musl.sh
#   OVVC_MUSL_OUT_DIR=/tmp/ovvc-musl scripts/build-musl.sh
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

target="${OVVC_MUSL_TARGET:-x86_64-unknown-linux-musl}"

if ! test -d "$(rustc --print sysroot)/lib/rustlib/$target"; then
    echo "error: Rust target $target is not installed" >&2
    echo "  install it with:" >&2
    echo "    rustup target add $target" >&2
    exit 1
fi

export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static"

out_dir="${OVVC_MUSL_OUT_DIR:-$ROOT/dist/musl/$target}"
build_dir="${CARGO_TARGET_DIR:-$ROOT/target}/$target/release"

echo "building ovvc-server for $target" >&2
cargo build --locked --release --target "$target" -p ovvc-server "$@"

mkdir -p "$out_dir"
install -m 0755 "$build_dir/ovvc-server" "$out_dir/ovvc-server"

echo "wrote ovvc-server to $out_dir" >&2
if command -v file >/dev/null 2>&1; then
    file "$out_dir/ovvc-server" >&2
fi
