#!/usr/bin/env python3
"""Unit tests for tools/vk_shaders.py."""

from __future__ import annotations

import contextlib
import io
import pathlib
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import vk_shaders as vs  # noqa: E402


class VkShadersTests(unittest.TestCase):
    def test_rust_array_formatting(self) -> None:
        rendered = vs.rust_array("TEST_SPV", [0x07230203, 0x00010000], "sample shader", "demo.vert")
        self.assertIn("/// Sample shader (glsl/demo.vert).", rendered)
        self.assertIn("pub const TEST_SPV: [u32; 2] = [", rendered)
        self.assertIn("0x07230203, 0x00010000,", rendered)

    def test_render_and_write_target_check_and_update(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            glsl_dir = root / "glsl"
            glsl_dir.mkdir()
            (glsl_dir / "demo.vert").write_text("void main() {}\n", encoding="utf-8")
            target = root / "shaders.rs"
            target.write_text(
                f"// header\n{vs.BEGIN}\nstale\n{vs.END}\n// footer\n", encoding="utf-8"
            )

            with (
                mock.patch.object(vs, "ROOT", root),
                mock.patch.object(vs, "compile_words", return_value=[0x07230203]),
            ):
                err = io.StringIO()
                with contextlib.redirect_stderr(err):
                    ok_drift = vs.write_target(
                        target,
                        glsl_dir,
                        [("DEMO_VERT", "demo.vert", "demo vertex")],
                        "naga 0.1",
                        root,
                        check=True,
                    )
                self.assertFalse(ok_drift)
                self.assertIn("DRIFT:", err.getvalue())

                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    ok_write = vs.write_target(
                        target,
                        glsl_dir,
                        [("DEMO_VERT", "demo.vert", "demo vertex")],
                        "naga 0.1",
                        root,
                        check=False,
                    )
                self.assertTrue(ok_write)
                content = target.read_text(encoding="utf-8")
                self.assertIn("// naga 0.1", content)
                self.assertIn("0x07230203,", content)

                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    ok_clean = vs.write_target(
                        target,
                        glsl_dir,
                        [("DEMO_VERT", "demo.vert", "demo vertex")],
                        "naga 0.1",
                        root,
                        check=True,
                    )
                self.assertTrue(ok_clean)
                self.assertIn("ok:", out.getvalue())


if __name__ == "__main__":
    unittest.main()
