#!/usr/bin/env python3
"""Ports the generated WASI preview 1 bindings to 64-bit memory.

The WASI definition is written for 32-bit memories: every pointer and size
crosses to the host as an `i32`. The 64-bit engine module keeps the calls and
their meaning and passes pointers and sizes as `i64`, which the browser app's
own host (`web/src/engine/wasi.ts`) accepts. Two places hold the bindings,
both generated code:

    patch_wasi64.py wasi-libc <wasi-libc checkout>
    patch_wasi64.py wasip1 <folder of the `wasip1` or `wasi` 0.11 crate>

The edits use pointer-sized types, so the patched sources still mean the same
on a 32-bit target. The script stops when the sources do not look as expected.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path


class PatchError(Exception):
    pass


def split_args(text: str) -> list[str]:
    """Splits an argument list at its top-level commas."""
    parts: list[str] = []
    depth = 0
    current = ""
    for char in text:
        if char in "([{<":
            depth += 1
        elif char in ")]}>":
            depth -= 1
        if char == "," and depth == 0:
            parts.append(current)
            current = ""
        else:
            current += char
    if current.strip():
        parts.append(current)
    return parts


def closing(text: str, start: int) -> int:
    """Index of the parenthesis that closes the one at `start`."""
    depth = 0
    for index in range(start, len(text)):
        if text[index] == "(":
            depth += 1
        elif text[index] == ")":
            depth -= 1
            if depth == 0:
                return index
    raise PatchError("unbalanced parentheses")


def patch_c_bindings(text: str) -> str:
    """`__wasilibc_real.c`: pointers and sizes become `intptr_t` arguments."""
    prefix = "__imported_wasi_snapshot_preview1_"
    names = sorted(set(re.findall(prefix + r"(\w+)", text)), key=len, reverse=True)
    if len(names) < 40:
        raise PatchError(f"only {len(names)} WASI imports found")
    for name in names:
        uses = [match.start() for match in re.finditer(prefix + name + r"\(", text)]
        if len(uses) != 2:
            raise PatchError(f"{name}: expected a declaration and a call, found {len(uses)}")
        declaration, call = uses
        # The wrapper's parameters and locals say which arguments are wide.
        wrapper = re.search(r"__wasi_" + name + r"\(", text[declaration + len(prefix) :])
        if wrapper is None:
            raise PatchError(f"{name}: no wrapper function")
        scope = text[declaration + len(prefix) + wrapper.start() : call]
        wide = set(re.findall(r"\*+\s*(\w+)\s*[,)]", scope))
        wide |= set(re.findall(r"\b(?:__wasi_size_t|size_t)\s+(\w+)", scope))
        wide |= set(re.findall(r"\*\*?(\w+)", scope))

        open_call = text.index("(", call)
        end_call = closing(text, open_call)
        arguments = split_args(text[open_call + 1 : end_call])
        wide_indexes = set()
        for index, argument in enumerate(arguments):
            cast = re.fullmatch(r"\s*\(int32_t\)\s*(\w+)\s*", argument)
            if cast and cast.group(1) in wide:
                wide_indexes.add(index)
                arguments[index] = argument.replace("(int32_t)", "(intptr_t)")
        text = text[: open_call + 1] + ",".join(arguments) + text[end_call:]

        open_declaration = text.index("(", declaration)
        end_declaration = closing(text, open_declaration)
        parameters = split_args(text[open_declaration + 1 : end_declaration])
        for index in wide_indexes:
            parameters[index] = parameters[index].replace("int32_t", "intptr_t")
        text = text[: open_declaration + 1] + ",".join(parameters) + text[end_declaration:]
    return text


def patch_c_header(text: str) -> str:
    """`wasi/wasip1.h`: allow wasm64, and check the layouts on wasm32 only."""
    guard = "#ifndef __wasm32__\n#error"
    if guard not in text:
        raise PatchError("wasip1.h has no wasm32 guard")
    text = text.replace(guard, "#if !defined(__wasm32__) && !defined(__wasm64__)\n#error", 1)
    text = text.replace("_Static_assert(", "__WASI_LAYOUT_ASSERT(")
    macro = (
        "#ifdef __wasm32__\n"
        "#define __WASI_LAYOUT_ASSERT(condition, message) _Static_assert(condition, message)\n"
        "#else\n"
        "/* Records with a pointer or a size are wider; the host knows the layout. */\n"
        '#define __WASI_LAYOUT_ASSERT(condition, message) _Static_assert(1, "")\n'
        "#endif\n\n"
    )
    return text.replace("#include <stddef.h>\n", macro + "#include <stddef.h>\n", 1)


def patch_atomics(text: str) -> str:
    """`atomic_arch.h`: musl's fallback compares pointers as 32-bit numbers."""
    if "a_cas_p" in text:
        raise PatchError("atomic_arch.h already defines a_cas_p")
    return text + (
        "\n#ifdef __wasm64__\n"
        "#define a_cas_p(p, t, s) \\\n"
        "  (__sync_val_compare_and_swap((void *volatile *)(p), (void *)(t), (void *)(s)))\n"
        "#endif\n"
    )


def patch_stack_pointer(text: str) -> str:
    """`__init_tls.c`: the stack pointer is as wide as a pointer."""
    old = '__asm__(".globaltype __stack_pointer, i32\\n"'
    if old not in text:
        raise PatchError("__init_tls.c does not read the stack pointer as expected")
    kinds = (
        "#ifdef __wasm64__\n#define STACK_POINTER_TYPE \"i64\"\n"
        "#else\n#define STACK_POINTER_TYPE \"i32\"\n#endif\n\n"
    )
    text = text.replace(old, '__asm__(".globaltype __stack_pointer, " STACK_POINTER_TYPE "\\n"')
    marker = "static inline unsigned char *get_stack_pointer()"
    return text.replace(marker, kinds + marker, 1)


def patch_rust_bindings(text: str) -> str:
    """`lib_generated.rs`: pointers and sizes become `isize` arguments."""
    module = text.index("pub mod wasi_snapshot_preview1")
    functions, imports = text[:module], text[module:]
    functions = functions.replace(".as_mut_ptr() as i32 as *const", ".as_mut_ptr() as *const")
    changed = 0
    position = 0
    while True:
        match = re.compile(r"wasi_snapshot_preview1::(\w+)\(").search(functions, position)
        if match is None:
            break
        name = match.group(1)
        start = functions.rindex("pub unsafe fn ", 0, match.start())
        signature = functions[start : match.start()]
        wide = set(re.findall(r"(\w+): (?:\*(?:mut|const) |Size\b)", signature))
        open_call = match.end() - 1
        end_call = closing(functions, open_call)
        arguments = split_args(functions[open_call + 1 : end_call])
        wide_indexes = []
        for index, argument in enumerate(arguments):
            bare = argument.strip()
            if not bare.endswith(" as i32"):
                continue
            value = bare.removesuffix(" as i32")
            if value in wide or value.endswith((".as_ptr()", ".as_mut_ptr()", ".len()")):
                wide_indexes.append(index)
                arguments[index] = argument.replace(" as i32", " as isize")
        functions = functions[: open_call + 1] + ",".join(arguments) + functions[end_call:]
        position = open_call

        declaration = re.search(r"pub fn " + name + r"\(([^)]*)\)", imports)
        if declaration is None:
            raise PatchError(f"{name}: no import declaration")
        parameters = split_args(declaration.group(1))
        for index in wide_indexes:
            parameters[index] = parameters[index].replace("i32", "isize")
        imports = imports[: declaration.start(1)] + ",".join(parameters) + imports[declaration.end(1) :]
        changed += 1
    if changed < 40:
        raise PatchError(f"only {changed} WASI calls found")
    return functions + imports


def drop_file_checksums(crate: Path) -> None:
    """Cargo refuses a vendored crate whose files differ from its list."""
    path = crate / ".cargo-checksum.json"
    if path.exists():
        path.write_text(json.dumps({**json.loads(path.read_text()), "files": {}}))


def rewrite(path: Path, patch) -> None:
    before = path.read_text()
    after = patch(before)
    if after == before:
        raise PatchError(f"{path}: nothing changed")
    path.write_text(after)
    print(f"patched {path}")


def main(arguments: list[str]) -> int:
    if len(arguments) != 2 or arguments[0] not in ("wasi-libc", "wasip1"):
        print(__doc__, file=sys.stderr)
        return 2
    root = Path(arguments[1])
    try:
        if arguments[0] == "wasi-libc":
            rewrite(root / "libc-bottom-half/sources/__wasilibc_real.c", patch_c_bindings)
            rewrite(root / "libc-bottom-half/headers/public/wasi/wasip1.h", patch_c_header)
            rewrite(root / "libc-top-half/musl/arch/wasm32/atomic_arch.h", patch_atomics)
            rewrite(root / "libc-top-half/musl/src/env/__init_tls.c", patch_stack_pointer)
        else:
            rewrite(root / "src/lib_generated.rs", patch_rust_bindings)
            drop_file_checksums(root)
    except (PatchError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
