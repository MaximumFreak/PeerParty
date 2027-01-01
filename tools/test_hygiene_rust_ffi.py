#!/usr/bin/env python3
"""Unit tests for on_enter LastErrorGuard enforcement in tools/hygiene/rust_ffi.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene.rust_ffi as rust_ffi  # noqa: E402

_REL = "crates/hooks/hook_rt/src/sys/hook/mod.rs"


class HygieneRustFfiTests(unittest.TestCase):
    def _write_hook_mod(self, root: pathlib.Path, body: str) -> None:
        p = root / _REL
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body, encoding="utf-8")

    def test_on_enter_with_live_guard_passes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._write_hook_mod(
                root,
                "crate::sys::ffi::ffi_fn! {\n"
                '    unsafe extern "C" fn on_enter(name: *const u8) {\n'
                "        if name.is_null() {\n"
                "            return;\n"
                "        }\n"
                "        let _err = crate::sys::win::LastErrorGuard::new();\n"
                "    }\n"
                "}\n",
            )
            self.assertEqual(
                rust_ffi.check_last_error_guard(root, ["crates/hooks/hook_rt/src"]),
                [],
            )

    def test_on_enter_without_guard_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._write_hook_mod(
                root,
                "crate::sys::ffi::ffi_fn! {\n"
                '    unsafe extern "C" fn on_enter(name: *const u8) {\n'
                "        if name.is_null() {\n"
                "            return;\n"
                "        }\n"
                "    }\n"
                "}\n",
            )
            hits = rust_ffi.check_last_error_guard(root, ["crates/hooks/hook_rt/src"])
            self.assertEqual(len(hits), 1, hits)
            self.assertIn("on_enter must bind a live `LastErrorGuard::new()`", hits[0])

    def test_on_enter_with_dropped_guard_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._write_hook_mod(
                root,
                "crate::sys::ffi::ffi_fn! {\n"
                '    unsafe extern "C" fn on_enter(name: *const u8) {\n'
                "        let _ = crate::sys::win::LastErrorGuard::new();\n"
                "    }\n"
                "}\n",
            )
            hits = rust_ffi.check_last_error_guard(root, ["crates/hooks/hook_rt/src"])
            self.assertTrue(any("dropped immediately" in h for h in hits), hits)
            self.assertTrue(any("must bind a live" in h for h in hits), hits)


if __name__ == "__main__":
    unittest.main()
