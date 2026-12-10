# Versions of the 64-bit engine build, sourced by the scripts beside it.
# The edits of patch_wasi64.py are checked against these; after a change of
# version the script stops where the sources no longer match.

# The wasi-libc commit of WASI SDK 34 (its VERSION file).
WASI_LIBC_COMMIT="2e6fb9d8ee0cdf9e431fbcabe8af3115de000a13"
# rustc 1.102.0-nightly (4d56d8a17 2026-12-09)
WASM64_NIGHTLY="nightly-2026-12-10"
NETWEEVIL_WASM64_TOOLS="${NETWEEVIL_WASM64_TOOLS:-$HOME/.local/opt/netweevil-wasm64}"
