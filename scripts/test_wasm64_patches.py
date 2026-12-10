"""Tests of the source edits that make the 64-bit engine build possible."""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "wasm64"))

import patch_crates  # noqa: E402
import patch_wasi64  # noqa: E402

C_WRAPPERS = """
int32_t __imported_wasi_snapshot_preview1_path_open(int32_t arg0, int32_t arg1,
                                                    int32_t arg2, int32_t arg3,
                                                    int64_t arg4, int32_t arg5)
    __attribute__((__import_module__("wasi_snapshot_preview1"),
                   __import_name__("path_open")));

__wasi_errno_t __wasi_path_open(__wasi_fd_t fd, __wasi_lookupflags_t dirflags,
                                const char *path, __wasi_rights_t rights,
                                __wasi_fd_t *retptr0) {
  size_t path_len = strlen(path);
  int32_t ret = __imported_wasi_snapshot_preview1_path_open(
      (int32_t)fd, dirflags, (int32_t)path, (int32_t)path_len, rights,
      (int32_t)retptr0);
  return (uint16_t)ret;
}
"""

RUST_WRAPPERS = """
pub unsafe fn fd_read(fd: Fd, iovs: IovecArray<'_>) -> Result<Size, Errno> {
    let mut rp0 = MaybeUninit::<Size>::uninit();
    let ret = wasi_snapshot_preview1::fd_read(
        fd as i32,
        iovs.as_ptr() as i32,
        iovs.len() as i32,
        rp0.as_mut_ptr() as i32,
    );
    match ret {
        0 => Ok(core::ptr::read(rp0.as_mut_ptr() as i32 as *const Size)),
        _ => Err(Errno(ret as u16)),
    }
}

pub mod wasi_snapshot_preview1 {
    extern "C" {
        pub fn fd_read(arg0: i32, arg1: i32, arg2: i32, arg3: i32) -> i32;
    }
}
"""


def fillers(count: int) -> str:
    """Calls without pointers, to reach the number the patches expect."""
    return "".join(
        f"int32_t __imported_wasi_snapshot_preview1_call{i}(int32_t arg0);\n"
        f"__wasi_errno_t __wasi_call{i}(__wasi_fd_t fd) {{ return __imported_wasi_snapshot_preview1_call{i}((int32_t)fd); }}\n"
        for i in range(count)
    )


class CBindings(unittest.TestCase):
    def test_pointers_and_sizes_widen_and_the_rest_stays(self):
        text = patch_wasi64.patch_c_bindings(fillers(40) + C_WRAPPERS)
        declaration = " ".join(text.split("preview1_path_open(")[1].split(")")[0].split())
        self.assertEqual(declaration, "int32_t arg0, int32_t arg1, intptr_t arg2, intptr_t arg3, int64_t arg4, intptr_t arg5")
        self.assertIn("(int32_t)fd, dirflags, (intptr_t)path, (intptr_t)path_len, rights,", text)
        self.assertIn("(intptr_t)retptr0);", text)
        self.assertIn("call7((int32_t)fd)", text)

    def test_unexpected_source_is_refused(self):
        with self.assertRaises(patch_wasi64.PatchError):
            patch_wasi64.patch_c_bindings(C_WRAPPERS)
        with self.assertRaises(patch_wasi64.PatchError):
            patch_wasi64.patch_c_header("#ifndef __wasm64__\n")
        with self.assertRaises(patch_wasi64.PatchError):
            patch_wasi64.patch_stack_pointer("nothing here")


class RustBindings(unittest.TestCase):
    def test_pointers_and_sizes_widen(self):
        calls = "".join(f"pub unsafe fn c{i}(fd: Fd) {{ wasi_snapshot_preview1::c{i}(fd as i32); }}\n" for i in range(40))
        imports = "".join(f"pub fn c{i}(arg0: i32) -> i32;\n" for i in range(40))
        text = patch_wasi64.patch_rust_bindings(calls + RUST_WRAPPERS + imports)
        self.assertIn("pub fn fd_read(arg0: i32, arg1: isize, arg2: isize, arg3: isize) -> i32;", text)
        self.assertIn("fd as i32,\n        iovs.as_ptr() as isize,\n        iovs.len() as isize,\n        rp0.as_mut_ptr() as isize", text)
        self.assertIn("core::ptr::read(rp0.as_mut_ptr() as *const Size)", text)
        self.assertIn("c3(fd as i32)", text)


class Crates(unittest.TestCase):
    def test_a_missing_crate_is_an_error(self):
        with tempfile.TemporaryDirectory() as folder, self.assertRaises(patch_wasi64.PatchError):
            patch_crates.patch_crates(Path(folder))


if __name__ == "__main__":
    unittest.main()
