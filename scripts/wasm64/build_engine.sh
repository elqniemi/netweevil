#!/usr/bin/env bash
# Builds the engine with 64-bit memory:
#
#   scripts/wasm64/build_engine.sh <output.wasm>
#
# Called by `scripts/build_web.sh --wasm64`, which sets WASI_SDK_PATH. See
# build_toolchain.sh for what it needs. Everything is written to
# target/wasm64 and the tools folder; Cargo.lock is not changed.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
OUT="$(realpath -m "$1")"
cd "$ROOT"
# shellcheck source=versions.sh
source "$HERE/versions.sh"
"$HERE/build_toolchain.sh"

TOOLS="$NETWEEVIL_WASM64_TOOLS"
WORK="${CARGO_TARGET_DIR:-$ROOT/target}/wasm64"
mkdir -p "$WORK"
CARGO="$(rustup which --toolchain "$WASM64_NIGHTLY" cargo)"

# A copy of the dependencies at their locked versions, with the few that
# take 32-bit WebAssembly for granted edited.
VENDOR_STAMP="$(sha256sum Cargo.lock "$TOOLS/rust.stamp" "$HERE/patch_crates.py" | sha256sum | cut -c1-16)"
if [[ "$(cat "$WORK/vendor.stamp" 2>/dev/null)" != "$VENDOR_STAMP" ]]; then
  echo "wasm64: copying the dependencies"
  rm -rf "$WORK/vendor" "$WORK/vendor.stamp"
  "$CARGO" vendor --locked --versioned-dirs "$WORK/vendor" >/dev/null 2>"$WORK/vendor.log" || { tail -20 "$WORK/vendor.log" >&2; exit 1; }
  python3 "$HERE/patch_crates.py" "$WORK/vendor"
  # The standard library is compiled too, and looks here for its own.
  cp -rn "$TOOLS"/rust/lib/rustlib/src/rust/library/vendor/. "$WORK/vendor/"
  echo "$VENDOR_STAMP" >"$WORK/vendor.stamp"
fi

export RUSTC="$TOOLS/rust/rustc"
export CC_wasm64_wasip1="$WASI_SDK_PATH/bin/clang"
export AR_wasm64_wasip1="$WASI_SDK_PATH/bin/llvm-ar"
export CFLAGS_wasm64_wasip1="--target=wasm64-wasip1 --sysroot=$TOOLS/sysroot ${CFLAGS_wasm64_wasip1:-}"
# As for the 32-bit module. The maximum is 16 GiB, the most browsers accept.
export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+simd128 -C link-arg=--import-memory -C link-arg=--max-memory=17179869184 -C link-arg=-zstack-size=8388608 -L native=$TOOLS/sysroot/lib/wasm64-wasip1"

"$CARGO" build -p netweevil-wasm --lib --profile wasm-release --locked \
  --target "$HERE/wasm64-wasip1.json" --target-dir "$WORK/build" \
  -Z json-target-spec -Z build-std=std,panic_abort \
  --config 'source.crates-io.replace-with="wasm64-vendor"' \
  --config "source.wasm64-vendor.directory=\"$WORK/vendor\""

mkdir -p "$(dirname "$OUT")"
BUILT="$WORK/build/wasm64-wasip1/wasm-release/netweevil_wasm.wasm"
WASM_OPT="web/node_modules/.bin/wasm-opt"
if [[ -x "$WASM_OPT" && "${NETWEEVIL_SKIP_WASM_OPT:-0}" != "1" ]]; then
  "$WASM_OPT" -O3 --enable-memory64 --enable-simd --enable-bulk-memory --enable-nontrapping-float-to-int \
    --enable-sign-ext --enable-mutable-globals "$BUILT" -o "$OUT"
else
  cp "$BUILT" "$OUT"
fi
echo "engine (64-bit memory): $(du -h "$OUT" | cut -f1) $OUT"
