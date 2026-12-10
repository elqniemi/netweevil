#!/usr/bin/env python3
"""Edits the few dependencies that take 32-bit WebAssembly for granted.

    patch_crates.py <folder from `cargo vendor --versioned-dirs`>

Each edit is a line or two; the script stops when a crate does not hold the
expected text, which is what a new version of it may do.
"""

from __future__ import annotations

import sys
from pathlib import Path

from patch_wasi64 import PatchError, drop_file_checksums, patch_rust_bindings, rewrite

WASI_ONLY_ON_WASM32 = 'all(target_arch = "wasm32", target_os = "wasi")'

# Folder pattern -> (file, text, replacement). Every text must be there.
CRATE_EDITS: dict[str, list[tuple[str, str, str]]] = {
    "getrandom-0.2.*": [("src/lib.rs", WASI_ONLY_ON_WASM32, 'target_os = "wasi"')],
    "getrandom-0.[34].*": [
        ("src/backends.rs", WASI_ONLY_ON_WASM32, 'target_os = "wasi"'),
        ("src/backends/wasi_p1.rs", "fn random_get(arg0: i32, arg1: i32) -> i32;", "fn random_get(arg0: isize, arg1: isize) -> i32;"),
        ("src/backends/wasi_p1.rs", "random_get(dest.as_mut_ptr() as i32, dest.len() as i32)", "random_get(dest.as_mut_ptr() as isize, dest.len() as isize)"),
    ],
    # The alignment of its buffers, by architecture.
    "arrow-buffer-*": [("src/alloc/alignment.rs", '#[cfg(target_arch = "wasm32")]', '#[cfg(target_family = "wasm")]')],
    # Compiles SQLite without threads and with the emulated POSIX calls.
    "libsqlite3-sys-*": [("build.rs", 'v.starts_with("wasm32-wasi")', 'v.starts_with("wasm32-wasi") || v.starts_with("wasm64-wasi")')],
    # Accepts an SQLite without threads.
    "rusqlite-*": [
        ("src/inner_connection.rs", '#[cfg(target_arch = "wasm32")]', '#[cfg(target_family = "wasm")]'),
        ("src/inner_connection.rs", '#[cfg(not(any(target_arch = "wasm32")))]', '#[cfg(not(target_family = "wasm"))]'),
    ],
}


def patch_crates(root: Path) -> None:
    for pattern, edits in CRATE_EDITS.items():
        folders = sorted(root.glob(pattern))
        if not folders:
            raise PatchError(f"no {pattern} under {root}")
        for folder in folders:
            for name, old, new in edits:
                path = folder / name
                text = path.read_text()
                if old not in text:
                    raise PatchError(f"{path}: expected {old!r}")
                path.write_text(text.replace(old, new))
            drop_file_checksums(folder)
            print(f"patched {folder}")
    for folder in sorted(root.glob("wasi-0.11.*")):
        rewrite(folder / "src/lib_generated.rs", patch_rust_bindings)
        drop_file_checksums(folder)


def main(arguments: list[str]) -> int:
    if len(arguments) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        patch_crates(Path(arguments[0]))
    except (PatchError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
