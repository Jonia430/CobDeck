#!/usr/bin/env bash
# Run on a native runner matching the Rust target architecture.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:?pass a Rust server target triple}
case "$target" in
  x86_64-unknown-linux-musl|aarch64-unknown-linux-musl)
    zig_target="${target%%-*}-linux-musl"
    export CC=musl-gcc
    export "CARGO_TARGET_$(echo "$target" | tr 'a-z-' 'A-Z_')_LINKER=musl-gcc"
    ;;
  x86_64-apple-darwin|aarch64-apple-darwin)
    zig_target="${target%%-*}-macos"
    ;;
  *) echo "Unsupported server target $target" >&2; exit 1 ;;
esac

export CARGO_TARGET_DIR="$PWD/target"
mkdir -p "$CARGO_TARGET_DIR"
build=$(mktemp -d "$CARGO_TARGET_DIR/ghostty.XXXXXXXX")
(
  cd "$build"
  base=https://release.files.ghostty.org/libghostty-vt/1.0.1
  for archive in libghostty-vt-1.0.1{,-deps}.tar.gz; do
    curl -fsSLO --retry 3 "$base/$archive"
  done
  shasum -a 256 -c <<'CHECKSUMS'
333dfce97641ef9b536bb9e08907ad86abaaada50e8f7417b70d9284adef37aa  libghostty-vt-1.0.1.tar.gz
91a4e10960a52bf5bf4b15aa2a2cddaff8a89d6cd903d3055bda4fd17de3356d  libghostty-vt-1.0.1-deps.tar.gz
CHECKSUMS
  tar -xzf libghostty-vt-1.0.1.tar.gz
  tar -xzf libghostty-vt-1.0.1-deps.tar.gz
  cd libghostty-vt-1.0.1
  zig build --system "$build/libghostty-vt-1.0.1-deps" --prefix "$build/install" \
    -Dtarget="$zig_target" -Dcpu=baseline -Doptimize=ReleaseFast -Dsimd=false
)
export COBDECK_GHOSTTY_LIB_DIR="$build/install/lib"
cargo build --release --locked -p cobdeck-server --target "$target"
binary="$CARGO_TARGET_DIR/$target/release/cobdeck-server"
"$binary" --version
if [[ $target == *linux* ]]; then
  if readelf -l "$binary" | grep INTERP; then
    echo "Expected static musl executable" >&2
    exit 1
  fi
fi
cargo test --locked -p cobdeck-server --target "$target" --test session_lifecycle --test transport
out="$CARGO_TARGET_DIR/server-assets/$target"
mkdir -p "$out"
cp "$binary" "$out/cobdeck-server"
(cd "$out" && shasum -a 256 cobdeck-server > SHA256SUMS)
