#!/usr/bin/env python3
"""Unit tests for tools/pe_hardening.ps1 -RequireCet debug directory validation."""

from __future__ import annotations

import pathlib
import re
import shutil
import struct
import subprocess
import tempfile
import unittest

_ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")


def _normalize_output(text: str) -> str:
    """Strip ANSI codes and PowerShell error-box wrapping prefixes for assertion matching."""
    cleaned = _ANSI_RE.sub("", text)
    lines = [line.split("|", 1)[1] if "|" in line else line for line in cleaned.splitlines()]
    return " ".join(" ".join(lines).split())


SCRIPT = pathlib.Path(__file__).resolve().parent / "pe_hardening.ps1"
PWSH = shutil.which("pwsh") or shutil.which("powershell")

# Minimal PE32+ layout constants.
PE_OFF = 0x80
OPT_OFF = PE_OFF + 24
OPT_SIZE = 240  # PE32+ standard OptionalHeader size with 16 data directories
SEC_TBL_OFF = OPT_OFF + OPT_SIZE
SEC_RVA = 0x1000
SEC_RAW = 0x200
SEC_SIZE = 0x200
DBG_DIR_RVA = SEC_RVA
DBG_DIR_RAW = SEC_RAW
PAYLOAD_BASE_OFFSET = 0x100  # within .rdata section


def _debug_entry(
    dbg_type: int,
    size_of_data: int,
    addr_of_raw_data: int,
    ptr_to_raw_data: int,
) -> bytes:
    """Build a 28-byte IMAGE_DEBUG_DIRECTORY entry."""
    return struct.pack(
        "<IIHHIIII",
        0,  # Characteristics
        0,  # TimeDateStamp
        0,  # MajorVersion
        0,  # MinorVersion
        dbg_type,
        size_of_data,
        addr_of_raw_data,
        ptr_to_raw_data,
    )


def _build_pe32_plus(
    debug_entries: list[tuple[int, int, int, int]],
    payloads: dict[int, bytes] | None = None,
) -> bytes:
    """Build a minimal synthetic PE32+ image with ASLR/NX/HIGHENTROPYVA and a debug directory."""
    buf = bytearray(SEC_RAW + SEC_SIZE)

    # DOS header ("MZ" = 0x00905A4D has bit 0 set, which previously triggered a false positive).
    buf[0:4] = b"MZ\x90\x00"
    struct.pack_into("<I", buf, 0x3C, PE_OFF)

    # PE signature + COFF header (20 bytes)
    struct.pack_into("<I", buf, PE_OFF, 0x00004550)
    struct.pack_into(
        "<HHIIIHH",
        buf,
        PE_OFF + 4,
        0x8664,  # Machine = AMD64
        1,  # NumberOfSections
        0,  # TimeDateStamp
        0,  # PointerToSymbolTable
        0,  # NumberOfSymbols
        OPT_SIZE,  # SizeOfOptionalHeader
        0x0022,  # Characteristics
    )

    # PE32+ OptionalHeader
    struct.pack_into("<H", buf, OPT_OFF, 0x020B)  # Magic = PE32+
    struct.pack_into("<Q", buf, OPT_OFF + 24, 0x140000000)  # ImageBase
    struct.pack_into("<I", buf, OPT_OFF + 60, SEC_RAW)  # SizeOfHeaders
    # DllCharacteristics: HIGHENTROPYVA | DYNAMICBASE | NXCOMPAT
    struct.pack_into("<H", buf, OPT_OFF + 70, 0x0020 | 0x0040 | 0x0100)
    struct.pack_into("<I", buf, OPT_OFF + 108, 16)  # NumberOfRvaAndSizes

    # IMAGE_DIRECTORY_ENTRY_DEBUG (index 6)
    dbg_bytes = b"".join(_debug_entry(*e) for e in debug_entries)
    data_dir_start = OPT_OFF + 112
    struct.pack_into("<II", buf, data_dir_start + 6 * 8, DBG_DIR_RVA, len(dbg_bytes))

    # Section header: .rdata
    struct.pack_into("<8s", buf, SEC_TBL_OFF, b".rdata\x00\x00")
    struct.pack_into(
        "<IIIIIIHHI",
        buf,
        SEC_TBL_OFF + 8,
        SEC_SIZE,  # VirtualSize
        SEC_RVA,  # VirtualAddress
        SEC_SIZE,  # SizeOfRawData
        SEC_RAW,  # PointerToRawData
        0,
        0,
        0,
        0,
        0x40000040,  # IMAGE_SCN_MEM_READ | IMAGE_SCN_CNT_INITIALIZED_DATA
    )

    buf[DBG_DIR_RAW : DBG_DIR_RAW + len(dbg_bytes)] = dbg_bytes
    for raw_off, data in (payloads or {}).items():
        buf[raw_off : raw_off + len(data)] = data
    return bytes(buf)


def _run_check(pe_bytes: bytes) -> subprocess.CompletedProcess[str]:
    assert PWSH is not None
    with tempfile.TemporaryDirectory() as tmp:
        pe_path = pathlib.Path(tmp) / "synthetic.exe"
        pe_path.write_bytes(pe_bytes)
        return subprocess.run(
            [
                PWSH,
                "-NoProfile",
                "-NonInteractive",
                "-File",
                str(SCRIPT),
                "-Path",
                str(pe_path),
                "-Format",
                "PE32+",
                "-RequireCet",
            ],
            capture_output=True,
            text=True,
            check=False,
        )


class PeHardeningScriptContractTests(unittest.TestCase):
    def test_convert_rva_rejects_zero(self) -> None:
        text = SCRIPT.read_text(encoding="utf-8")
        self.assertIn("if ($Rva -eq 0)", text)
        self.assertIn("return -1", text)

    def test_require_cet_rejects_zero_offsets_and_multiple_entries(self) -> None:
        text = SCRIPT.read_text(encoding="utf-8")
        self.assertIn("$ptrToRawData -eq 0 -and $addrOfRawData -eq 0", text)
        self.assertIn("$ptrToRawData -ne 0 -and $addrOfRawData -ne 0", text)
        self.assertIn("mismatched EX_DLLCHARACTERISTICS debug entry offsets", text)
        self.assertIn("multiple disagreeing EX_DLLCHARACTERISTICS debug entries", text)
        self.assertIn("multiple EX_DLLCHARACTERISTICS debug entries", text)
        # Ensure we no longer short-circuit on the first type-20 entry.
        cet_section = text.split("if ($RequireCet)", 1)[1].split("if ($ForbidDynamicCrt)", 1)[0]
        self.assertNotIn("break", cet_section)


@unittest.skipUnless(PWSH is not None, "pwsh/powershell not available on PATH")
class PeHardeningRequireCetTests(unittest.TestCase):
    def test_valid_cet_via_pointer_to_raw_data(self) -> None:
        payload_off = SEC_RAW + PAYLOAD_BASE_OFFSET
        pe = _build_pe32_plus(
            [(20, 4, 0, payload_off)],
            {payload_off: struct.pack("<I", 0x0001)},
        )
        res = _run_check(pe)
        self.assertEqual(res.returncode, 0, msg=res.stdout + res.stderr)
        self.assertIn("CET_COMPAT", res.stdout)

    def test_valid_cet_via_address_of_raw_data(self) -> None:
        payload_off = SEC_RAW + PAYLOAD_BASE_OFFSET
        payload_rva = SEC_RVA + PAYLOAD_BASE_OFFSET
        pe = _build_pe32_plus(
            [(20, 4, payload_rva, 0)],
            {payload_off: struct.pack("<I", 0x0001)},
        )
        res = _run_check(pe)
        self.assertEqual(res.returncode, 0, msg=res.stdout + res.stderr)
        self.assertIn("CET_COMPAT", res.stdout)

    def test_valid_cet_via_matching_pointer_and_rva(self) -> None:
        payload_off = SEC_RAW + PAYLOAD_BASE_OFFSET
        payload_rva = SEC_RVA + PAYLOAD_BASE_OFFSET
        pe = _build_pe32_plus(
            [(20, 4, payload_rva, payload_off)],
            {payload_off: struct.pack("<I", 0x0001)},
        )
        res = _run_check(pe)
        self.assertEqual(res.returncode, 0, msg=res.stdout + res.stderr)
        self.assertIn("CET_COMPAT", res.stdout)

    def test_rejects_mismatched_pointer_and_rva(self) -> None:
        payload_off = SEC_RAW + PAYLOAD_BASE_OFFSET
        other_rva = SEC_RVA + PAYLOAD_BASE_OFFSET + 4
        pe = _build_pe32_plus(
            [(20, 4, other_rva, payload_off)],
            {
                payload_off: struct.pack("<I", 0x0001),
                payload_off + 4: struct.pack("<I", 0x0000),
            },
        )
        res = _run_check(pe)
        self.assertNotEqual(res.returncode, 0, msg="expected failure for mismatched offsets")
        self.assertIn(
            "mismatched EX_DLLCHARACTERISTICS debug entry offsets",
            _normalize_output(res.stdout + res.stderr),
        )

    def test_rejects_zero_pointer_and_zero_rva(self) -> None:
        # Must NOT fall back to RVA 0 -> file offset 0 (DOS header "MZ" = 0x00905A4D).
        pe = _build_pe32_plus([(20, 4, 0, 0)])
        res = _run_check(pe)
        self.assertNotEqual(res.returncode, 0, msg="expected failure for zero offsets")
        self.assertIn(
            "zero PointerToRawData and AddressOfRawData",
            _normalize_output(res.stdout + res.stderr),
        )

    def test_rejects_missing_cet_bit(self) -> None:
        payload_off = SEC_RAW + PAYLOAD_BASE_OFFSET
        pe = _build_pe32_plus(
            [(20, 4, 0, payload_off)],
            {payload_off: struct.pack("<I", 0x0000)},
        )
        res = _run_check(pe)
        self.assertNotEqual(res.returncode, 0, msg="expected failure for CET bit 0")
        self.assertIn("missing /CETCOMPAT", _normalize_output(res.stdout + res.stderr))

    def test_rejects_duplicate_type20_entries(self) -> None:
        off1 = SEC_RAW + PAYLOAD_BASE_OFFSET
        off2 = off1 + 4
        pe = _build_pe32_plus(
            [(20, 4, 0, off1), (20, 4, 0, off2)],
            {off1: struct.pack("<I", 0x0001), off2: struct.pack("<I", 0x0001)},
        )
        res = _run_check(pe)
        self.assertNotEqual(res.returncode, 0, msg="expected failure for duplicate type-20 entries")
        self.assertIn(
            "multiple EX_DLLCHARACTERISTICS debug entries (2)",
            _normalize_output(res.stdout + res.stderr),
        )

    def test_rejects_disagreeing_type20_entries(self) -> None:
        off1 = SEC_RAW + PAYLOAD_BASE_OFFSET
        off2 = off1 + 4
        pe = _build_pe32_plus(
            [(20, 4, 0, off1), (20, 4, 0, off2)],
            {off1: struct.pack("<I", 0x0001), off2: struct.pack("<I", 0x0000)},
        )
        res = _run_check(pe)
        self.assertNotEqual(
            res.returncode, 0, msg="expected failure for disagreeing type-20 entries"
        )
        self.assertIn(
            "multiple disagreeing EX_DLLCHARACTERISTICS debug entries (0x00000001 vs 0x00000000)",
            _normalize_output(res.stdout + res.stderr),
        )

    def test_ignores_other_debug_types_before_valid_cet(self) -> None:
        payload_off = SEC_RAW + PAYLOAD_BASE_OFFSET
        pe = _build_pe32_plus(
            [(2, 24, 0, 0), (20, 4, 0, payload_off)],
            {payload_off: struct.pack("<I", 0x0001)},
        )
        res = _run_check(pe)
        self.assertEqual(res.returncode, 0, msg=res.stdout + res.stderr)
        self.assertIn("CET_COMPAT", res.stdout)


if __name__ == "__main__":
    unittest.main()
