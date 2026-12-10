#!/usr/bin/env bash
# Assembles the toolchain of the 64-bit engine module. No published
# toolchain has a 64-bit WASI target, so this builds one from upstream
# sources with the edits in patch_wasi64.py:
#
#   <tools>/sysroot   wasi-libc for wasm64-wasip1 (C headers and libraries)
#   <tools>/rust      a Rust sysroot whose standard library source has
#                     64-bit WASI bindings (compiled by -Zbuild-std), and
#                     `rustc`, a wrapper that uses it
#
# <tools> is NETWEEVIL_WASM64_TOOLS, by default
# ~/.local/opt/netweevil-wasm64. The steps are skipped when they are done
# for the versions below; delete the folder to start again.
#
# Needs WASI_SDK_PATH (scripts/build_web.sh finds it), rustup, git, python3
# and cmake with ninja. Without those two on the PATH they are taken through
# `uvx`.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=versions.sh
source "$HERE/versions.sh"

if [[ ! -x "${WASI_SDK_PATH:-}/bin/clang" ]]; then
  echo "error: set WASI_SDK_PATH to the WASI SDK" >&2
  exit 1
fi

TOOLS="$NETWEEVIL_WASM64_TOOLS"
mkdir -p "$TOOLS"
STAMP="$WASI_LIBC_COMMIT $("$WASI_SDK_PATH/bin/clang" --version | head -1) $(sha256sum "$HERE/patch_wasi64.py" "$HERE/build_toolchain.sh" | sha256sum | cut -c1-16)"

# --- C library -----------------------------------------------------------
if [[ "$(cat "$TOOLS/sysroot.stamp" 2>/dev/null)" != "$STAMP" ]]; then
  echo "wasm64: building wasi-libc $WASI_LIBC_COMMIT"
  rm -rf "$TOOLS/wasi-libc" "$TOOLS/build-libc" "$TOOLS/sysroot" "$TOOLS/sysroot.stamp"
  git init -q "$TOOLS/wasi-libc"
  git -C "$TOOLS/wasi-libc" fetch -q --depth 1 https://github.com/WebAssembly/wasi-libc "$WASI_LIBC_COMMIT"
  git -C "$TOOLS/wasi-libc" checkout -q FETCH_HEAD
  python3 "$HERE/patch_wasi64.py" wasi-libc "$TOOLS/wasi-libc"
  if command -v cmake >/dev/null && command -v ninja >/dev/null; then
    CMAKE=(cmake)
  else
    CMAKE=(uvx --from cmake --with ninja cmake)
  fi
  # The compiler runtime is only used to link shared libraries, which are
  # off, but the build wants a file. The engine gets these functions from
  # Rust's compiler_builtins.
  "${CMAKE[@]}" -G Ninja -S "$TOOLS/wasi-libc" -B "$TOOLS/build-libc" -Wno-dev \
    -DCMAKE_C_COMPILER="$WASI_SDK_PATH/bin/clang" -DCMAKE_AR="$WASI_SDK_PATH/bin/llvm-ar" \
    -DCMAKE_RANLIB="$WASI_SDK_PATH/bin/llvm-ranlib" -DCMAKE_NM="$WASI_SDK_PATH/bin/llvm-nm" \
    -DTARGET_TRIPLE=wasm64-wasip1 -DBUILD_SHARED=OFF -DBINDINGS_TARGET=OFF \
    -DBUILTINS_LIB="$(echo "$WASI_SDK_PATH"/lib/clang/*/lib/wasm32-unknown-wasip1/libclang_rt.builtins.a)" >"$TOOLS/libc-build.log" 2>&1 \
    && "${CMAKE[@]}" --build "$TOOLS/build-libc" --target sysroot >>"$TOOLS/libc-build.log" 2>&1 \
    || { tail -40 "$TOOLS/libc-build.log" >&2; exit 1; }
  cp -r "$TOOLS/build-libc/sysroot" "$TOOLS/sysroot"
  rm -rf "$TOOLS/build-libc" "$TOOLS/wasi-libc"
  echo "$STAMP" >"$TOOLS/sysroot.stamp"
fi

# --- Rust standard library ----------------------------------------------
if ! rustup run "$WASM64_NIGHTLY" rustc --version >/dev/null 2>&1; then
  rustup toolchain install "$WASM64_NIGHTLY" --profile minimal --component rust-src --no-self-update
fi
NIGHTLY_ROOT="$(rustup run "$WASM64_NIGHTLY" rustc --print sysroot)"
if [[ ! -d "$NIGHTLY_ROOT/lib/rustlib/src/rust/library" ]]; then
  rustup component add rust-src --toolchain "$WASM64_NIGHTLY"
fi
RUST_STAMP="$WASM64_NIGHTLY $STAMP"
if [[ "$(cat "$TOOLS/rust.stamp" 2>/dev/null)" != "$RUST_STAMP" ]]; then
  echo "wasm64: preparing the standard library source of $WASM64_NIGHTLY"
  RUST="$TOOLS/rust"
  rm -rf "$RUST" "$TOOLS/rust.stamp"
  mkdir -p "$RUST/lib/rustlib/src/rust" "$RUST/lib/rustlib/wasm64-wasip1/lib/self-contained"
  # Everything but the library source stays the toolchain's own.
  for entry in "$NIGHTLY_ROOT"/lib/*; do
    [[ "$(basename "$entry")" == rustlib ]] || ln -s "$entry" "$RUST/lib/"
  done
  for entry in "$NIGHTLY_ROOT"/lib/rustlib/*; do
    [[ "$(basename "$entry")" == src ]] || ln -s "$entry" "$RUST/lib/rustlib/"
  done
  cp -r "$NIGHTLY_ROOT/lib/rustlib/src/rust/library" "$RUST/lib/rustlib/src/rust/library"
  for crate in "$RUST"/lib/rustlib/src/rust/library/vendor/wasip1-*; do
    python3 "$HERE/patch_wasi64.py" wasip1 "$crate"
  done
  cp "$TOOLS"/sysroot/lib/wasm64-wasip1/{crt1-command.o,crt1-reactor.o,libc.a} "$RUST/lib/rustlib/wasm64-wasip1/lib/self-contained/"
  cat >"$RUST/rustc" <<WRAPPER
#!/bin/sh
exec "$NIGHTLY_ROOT/bin/rustc" --sysroot "$RUST" "\$@"
WRAPPER
  chmod +x "$RUST/rustc"
  echo "$RUST_STAMP" >"$TOOLS/rust.stamp"
fi
echo "wasm64: tools in $TOOLS"
