#!/usr/bin/env python3
"""Unit tests for tools/_vtable_common.py, tools/galaxy_vtables.py, and tools/steam_vtables.py."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import _vtable_common as vc  # noqa: E402
import galaxy_vtables as gv  # noqa: E402
import steam_vtables as sv  # noqa: E402


class VtableToolsTests(unittest.TestCase):
    def test_vtable_common_helpers(self) -> None:
        raw = "int a; /* block\ncomment */ // line\nint b;"
        cleaned = vc.strip_comments(raw)
        self.assertNotIn("block", cleaned)
        self.assertNotIn("line", cleaned)
        self.assertIn("int a;", cleaned)
        self.assertIn("int b;", cleaned)

        src = "class IFoo { public: int helper() { return 1; } virtual void Bar(int x = 0) = 0; };"
        body = vc.class_body(src, "IFoo")
        assert body is not None
        flat = vc.flatten_body(body)
        self.assertNotIn("return 1", flat)
        self.assertEqual(vc.norm_params("const char* name, int count = 0"), ("const char *", "int"))

        grouped = vc.group_overloads([("A", 1), ("B", 0), ("A", 2)])
        self.assertEqual(grouped, [("A", 2), ("A", 1), ("B", 0)])

        pool, idx = vc.intern_names([["foo", "bar"], ["bar", "baz"]])
        self.assertEqual(pool, ["foo", "bar", "baz"])
        self.assertEqual(idx, {"foo": 0, "bar": 1, "baz": 2})

    def test_galaxy_vtables_parsing(self) -> None:
        self.assertEqual(gv.vkey("1.152.10"), [1, 152, 10])
        self.assertEqual(gv.listener_at("int a, IFooListener* l"), 1)
        self.assertIsNone(gv.listener_at("int a, const char* s"))

        body = """
        public:
            virtual ~IDemo() {}
            virtual void DoThing(int x) = 0;
            virtual void DoThing(int x, IDemoListener* l) = 0;
        """
        ms = gv.methods(body)
        self.assertEqual([m[0] for m in ms], ["~", "DoThing", "DoThing"])
        self.assertEqual(ms[1][2], 1)

        enum_text = """
        enum ListenerType {
            LISTENER_TYPE_BEGIN,
            AUTH = 0,
            LOBBY,
            LISTENER_TYPE_END
        };
        """
        self.assertEqual(gv.listener_types(enum_text), ["AUTH", "LOBBY"])

    def test_steam_vtables_preprocess_and_methods(self) -> None:
        self.assertTrue(sv.condition("defined(_WIN32) && !defined(MACOS)"))
        self.assertFalse(sv.condition("defined(UNKNOWN_FLAG)"))
        src = """
        #ifdef _WIN32
        virtual void WinOnly() = 0;
        #else
        virtual void OtherOnly() = 0;
        #endif
        virtual int GetCount(void) const = 0;
        """
        pre = sv.preprocess(src)
        self.assertIn("WinOnly", pre)
        self.assertNotIn("OtherOnly", pre)
        ms = sv.methods(pre)
        self.assertEqual([n for n, _ in ms], ["WinOnly", "GetCount"])
        self.assertTrue(ms[1][1][2])  # const flag


if __name__ == "__main__":
    unittest.main()
