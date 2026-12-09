#!/usr/bin/env bash
# Builds the browser app: the engine as a WebAssembly module, then the
# static site in web/dist.
#
#   scripts/build_web.sh            engine + site
#   scripts/build_web.sh --engine   engine only (web/public/engine/netweevil.wasm)
#
# Needs the Rust target (`rustup target add wasm32-wasip1`), pnpm and the
# WASI SDK (https://github.com/WebAssembly/wasi-sdk/releases), which compiles
# SQLite for the target. Unpack it and set WASI_SDK_PATH to its folder; the
# script also looks in /opt/wasi-sdk and ~/.local/opt/wasi-sdk*.
# `wasm-opt` is taken from web/node_modules (the binaryen package) when the
# dependencies are installed; without it the module is used as rustc made it.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

ENGINE_ONLY=0
if [[ "${1:-}" == "--engine" ]]; then
  ENGINE_ONLY=1
fi

if [[ -z "${WASI_SDK_PATH:-}" ]]; then
  for candidate in /opt/wasi-sdk "$HOME"/.local/opt/wasi-sdk*; do
    if [[ -x "$candidate/bin/clang" ]]; then
      WASI_SDK_PATH="$candidate"
    fi
  done
fi
if [[ -z "${WASI_SDK_PATH:-}" || ! -x "$WASI_SDK_PATH/bin/clang" ]]; then
  echo "error: the WASI SDK was not found; set WASI_SDK_PATH (see the top of this script)" >&2
  exit 1
fi
export WASI_SDK_PATH
export CC_wasm32_wasip1="$WASI_SDK_PATH/bin/clang"
export AR_wasm32_wasip1="$WASI_SDK_PATH/bin/llvm-ar"
export CFLAGS_wasm32_wasip1="--sysroot=$WASI_SDK_PATH/share/wasi-sysroot ${CFLAGS_wasm32_wasip1:-}"

# simd128 and the other features below are in every browser that has the
# storage API the app needs. The memory is imported so the page can give
# each worker its own ceiling; the stack is larger than the 1 MB default
# because route unpacking and parallel sorts recurse.
export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+simd128,+bulk-memory,+nontrapping-fptoint,+sign-ext,+mutable-globals -C link-arg=--import-memory -C link-arg=--max-memory=4294967296 -C link-arg=-zstack-size=8388608"

cargo build -p netweevil-wasm --lib --target wasm32-wasip1 --profile wasm-release

OUT="web/public/engine"
mkdir -p "$OUT"
BUILT="target/wasm32-wasip1/wasm-release/netweevil_wasm.wasm"
WASM_OPT="web/node_modules/.bin/wasm-opt"
if [[ -x "$WASM_OPT" && "${NETWEEVIL_SKIP_WASM_OPT:-0}" != "1" ]]; then
  "$WASM_OPT" -O3 --enable-simd --enable-bulk-memory --enable-nontrapping-float-to-int \
    --enable-sign-ext --enable-mutable-globals "$BUILT" -o "$OUT/netweevil.wasm"
else
  cp "$BUILT" "$OUT/netweevil.wasm"
fi
echo "engine: $(du -h "$OUT/netweevil.wasm" | cut -f1) $OUT/netweevil.wasm"

if [[ "$ENGINE_ONLY" == "1" ]]; then
  exit 0
fi

pnpm --dir web install --frozen-lockfile
pnpm --dir web build
echo "site: web/dist ($(du -sh web/dist | cut -f1))"
