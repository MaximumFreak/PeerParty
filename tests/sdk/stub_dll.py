"""Builds minimal x64 Windows PE32+ stub DLLs in pure Python for headless CI probes.

Used by probes that only need PeerParty's module watcher / GetProcAddress swap layer to
recognize an SDK DLL by its export names without shipping any third-party SDK binaries.
"""
import os
import struct


def build_x64_stub_dll(dll_name: str, exports: list[str]) -> bytes:
    """Return bytes of a valid x64 Windows DLL exporting `exports` as no-op stubs."""
    names = sorted(exports)
    n = len(names)
    if n == 0 or n > 12:
        raise ValueError(f"expected 1..12 exports, got {n}")

    # .text (RVA 0x1000, file offset 0x200, raw size 0x200):
    #   +0x00: DllMain -> mov eax, 1; ret
    #   +0x20 + i*0x20: export stub -> sub rsp, 0x28; xor eax, eax; add rsp, 0x28; ret
    dll_main = b"\xb8\x01\x00\x00\x00\xc3".ljust(0x20, b"\x90")
    fn_stub = b"\x48\x83\xec\x28\x31\xc0\x48\x83\xc4\x28\xc3".ljust(0x20, b"\x90")
    text = bytearray(dll_main)
    func_rvas = []
    for _i in range(n):
        func_rvas.append(0x1000 + len(text))
        text.extend(fn_stub)
    assert len(text) <= 0x200
    text.extend(b"\x00" * (0x200 - len(text)))

    # .rdata (RVA 0x2000, file offset 0x400, raw size 0x200): IMAGE_EXPORT_DIRECTORY + tables + strings.
    base_rva = 0x2000
    funcs_off = 40
    names_off = funcs_off + 4 * n
    ords_off = names_off + 4 * n
    str_off = ords_off + 2 * n

    strings = bytearray()
    dll_name_rva = base_rva + str_off + len(strings)
    strings.extend(dll_name.encode("ascii") + b"\x00")
    name_rvas = []
    for name in names:
        name_rvas.append(base_rva + str_off + len(strings))
        strings.extend(name.encode("ascii") + b"\x00")

    rdata = bytearray()
    rdata.extend(struct.pack(
        "<IIHHIIIIIII",
        0, 0, 0, 0,
        dll_name_rva,
        1,
        n,
        n,
        base_rva + funcs_off,
        base_rva + names_off,
        base_rva + ords_off,
    ))
    for rva in func_rvas:
        rdata.extend(struct.pack("<I", rva))
    for rva in name_rvas:
        rdata.extend(struct.pack("<I", rva))
    for i in range(n):
        rdata.extend(struct.pack("<H", i))
    rdata.extend(strings)
    export_dir_size = len(rdata)
    assert export_dir_size <= 0x200
    rdata.extend(b"\x00" * (0x200 - len(rdata)))

    # DOS header (0x00..0x80)
    dos = bytearray(0x80)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, 0x80)

    # PE signature + COFF header (0x80..0x98)
    pe_coff = b"PE\x00\x00" + struct.pack(
        "<HHIIIHH",
        0x8664,  # AMD64
        2,       # NumberOfSections
        0, 0, 0,
        0xF0,    # SizeOfOptionalHeader (PE32+)
        0x2022,  # EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE | DLL
    )

    # PE32+ Optional header (0x98..0x188, 240 bytes)
    opt = struct.pack(
        "<HBBIIIIIQIIHHHHHHIIIIHHQQQQII",
        0x20B,        # Magic (PE32+)
        14, 0,        # LinkerVersion
        0x200,        # SizeOfCode
        0x200,        # SizeOfInitializedData
        0,            # SizeOfUninitializedData
        0x1000,       # AddressOfEntryPoint (DllMain)
        0x1000,       # BaseOfCode
        0x180000000,  # ImageBase
        0x1000,       # SectionAlignment
        0x200,        # FileAlignment
        6, 0,         # OSVersion
        0, 0,         # ImageVersion
        6, 0,         # SubsystemVersion
        0,            # Win32VersionValue
        0x3000,       # SizeOfImage
        0x200,        # SizeOfHeaders
        0,            # CheckSum
        3,            # Subsystem (CUI)
        0x0160,       # DllCharacteristics (HIGH_ENTROPY_VA | DYNAMIC_BASE | NX_COMPAT)
        0x100000,     # SizeOfStackReserve
        0x1000,       # SizeOfStackCommit
        0x100000,     # SizeOfHeapReserve
        0x1000,       # SizeOfHeapCommit
        0,            # LoaderFlags
        16,           # NumberOfRvaAndSizes
    )
    dirs = struct.pack("<II", base_rva, export_dir_size) + b"\x00" * (15 * 8)
    assert len(opt) + len(dirs) == 0xF0

    # Section headers (0x188..0x1D8)
    sec_text = struct.pack(
        "<8sIIIIIIHHI", b".text", 0x1000, 0x1000, 0x200, 0x200, 0, 0, 0, 0, 0x60000020
    )
    sec_rdata = struct.pack(
        "<8sIIIIIIHHI", b".rdata", 0x1000, 0x2000, 0x200, 0x400, 0, 0, 0, 0, 0x40000040
    )

    headers = bytes(dos) + pe_coff + opt + dirs + sec_text + sec_rdata
    assert len(headers) <= 0x200
    headers = headers.ljust(0x200, b"\x00")
    return headers + bytes(text) + bytes(rdata)


def ensure_stub_dll(path: str, exports: list[str]) -> str:
    """Write a synthetic x64 stub DLL to `path` and return `path`."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    data = build_x64_stub_dll(os.path.basename(path), exports)
    with open(path, "wb") as fh:
        fh.write(data)
    return path
