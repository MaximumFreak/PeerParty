#!/usr/bin/env python3
"""Unit tests for tools/eos_table.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import eos_table as et  # noqa: E402


class EosTableTests(unittest.TestCase):
    def test_helpers_ptype_bare_slots_and_out_handle(self) -> None:
        self.assertEqual(et.ptype("const char* Name"), "const char *")
        self.assertEqual(et.bare("const EOS_ProductUserId*"), "EOS_ProductUserId")
        self.assertEqual(
            et.slots(["uint64_t Id", "const char* Name", "int32_t N"], et.U64_TYPES), 4
        )
        self.assertTrue(et.is_out_handle("EOS_Foo** OutFoo"))
        self.assertTrue(et.is_out_handle("EOS_HFoo* OutHandle"))
        self.assertFalse(et.is_out_handle("char* OutBuffer"))

    def test_parse_and_classify_synthetic_header(self) -> None:
        header = """
        // Comment to strip
        typedef uint64_t EOS_CustomId;
        EOS_STRUCT(EOS_DemoCallbackInfo, (
            EOS_EResult ResultCode;
            void* ClientData;
        ));
        EOS_STRUCT(EOS_AfterPtrInfo, (
            EOS_EResult ResultCode;
            EOS_ProductUserId LocalUserId;
            void* ClientData;
        ));
        EOS_STRUCT(EOS_AfterU32Info, (
            EOS_EResult ResultCode;
            uint32_t SnapshotId;
            void* ClientData;
        ));
        EOS_DECLARE_CALLBACK(EOS_OnDemo, const EOS_DemoCallbackInfo* Data);
        EOS_DECLARE_CALLBACK(EOS_OnPtr, const EOS_AfterPtrInfo* Data);
        EOS_DECLARE_CALLBACK(EOS_OnU32, const EOS_AfterU32Info* Data);
        EOS_DECLARE_FUNC(EOS_EResult) EOS_Initialize(const void* Opts);
        EOS_DECLARE_FUNC(void) EOS_Demo_Async(EOS_HDemo H, const void* O, void* CD, const EOS_OnDemo Cb);
        EOS_DECLARE_FUNC(void) EOS_Demo_AsyncPtr(EOS_HDemo H, const void* O, void* CD, const EOS_OnPtr Cb);
        EOS_DECLARE_FUNC(void) EOS_Demo_AsyncU32(EOS_HDemo H, const void* O, void* CD, const EOS_OnU32 Cb);
        EOS_DECLARE_FUNC(EOS_NotificationId) EOS_Demo_AddNotifyFoo(EOS_HDemo H, const void* O, void* CD, const EOS_OnDemo Cb);
        EOS_DECLARE_FUNC(EOS_EResult) EOS_Demo_CopyItem(EOS_HDemo H, const void* O, EOS_Item** OutItem);
        EOS_DECLARE_FUNC(EOS_EResult) EOS_Demo_DoWork(EOS_HDemo H, EOS_CustomId Id);
        EOS_DECLARE_FUNC(uint32_t) EOS_Demo_GetCount(EOS_HDemo H);
        """
        with tempfile.TemporaryDirectory() as tmp:
            d = pathlib.Path(tmp)
            (d / "eos_demo.h").write_text(header, encoding="utf-8")
            funcs, callbacks, structs, u64 = et.parse(d)

        def cls(name: str) -> str:
            ret, params = funcs[name]
            return str(et.classify(name, ret, params, callbacks, structs))

        self.assertIn("EOS_CustomId", u64)
        self.assertEqual(cls("EOS_Initialize"), "pass")
        self.assertEqual(cls("EOS_Demo_Async"), "async")
        self.assertEqual(cls("EOS_Demo_AsyncPtr"), "async_after_ptr")
        self.assertEqual(cls("EOS_Demo_AsyncU32"), "async_after_u32")
        self.assertEqual(cls("EOS_Demo_AddNotifyFoo"), "add_notify")
        self.assertEqual(cls("EOS_Demo_CopyItem"), "copy2")
        self.assertEqual(cls("EOS_Demo_DoWork"), "result")
        self.assertEqual(cls("EOS_Demo_GetCount"), "zero")
        self.assertEqual(et.slots(funcs["EOS_Demo_DoWork"][1], u64), 3)


if __name__ == "__main__":
    unittest.main()
