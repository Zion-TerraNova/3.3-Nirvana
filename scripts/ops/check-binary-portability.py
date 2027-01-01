#!/usr/bin/env python3
"""Fail a release when a native binary would not start on a normal user's PC.

  python3 scripts/ops/check-binary-portability.py <file-or-dir>...

Linux:   highest required GLIBC must be <= 2.35 (Ubuntu 22.04, Debian 12) and a
         needed libOpenCL.so.1 must be bundled next to the binary.
Windows: no dependency on the separately installed Visual C++ runtime, and
         OpenCL.dll only loaded on first use.
macOS:   Mach-O binaries only link system libraries (checked by `otool`).
"""
import re
import shutil
import struct
import subprocess
import sys
from pathlib import Path

MAX_GLIBC = (2, 35)
BINARIES = ("zion-miner", "zion-node", "zion", "derive_addr")
VC_RUNTIME = re.compile(r"^(vcruntime|msvcp|concrt|vcomp)\d+.*\.dll$", re.IGNORECASE)


def cstr(data, offset):
    return data[offset:data.index(b"\0", offset)].decode("ascii", "replace")


def elf_info(data):
    """Return (needed libraries, highest GLIBC version) of a 64-bit LE ELF."""
    shoff = struct.unpack_from("<Q", data, 0x28)[0]
    shentsize, shnum = struct.unpack_from("<HH", data, 0x3A)
    sections = [struct.unpack_from("<IIQQQQIIQQ", data, shoff + i * shentsize) for i in range(shnum)]
    needed = []
    for section in sections:
        if section[1] != 6:  # SHT_DYNAMIC
            continue
        strings = sections[section[6]][4]
        for offset in range(section[4], section[4] + section[5], 16):
            tag, value = struct.unpack_from("<qQ", data, offset)
            if tag == 0:
                break
            if tag == 1:  # DT_NEEDED
                needed.append(cstr(data, strings + value))
    versions = {tuple(map(int, v.split(b"."))) for v in re.findall(rb"\0GLIBC_(\d+\.\d+)", data)}
    return needed, max(versions, default=(0, 0))


def pe_imports(data):
    """Return DLL names from the import table of a PE32+ image."""
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    count = struct.unpack_from("<H", data, pe + 6)[0]
    optional_size = struct.unpack_from("<H", data, pe + 20)[0]
    optional = pe + 24
    import_rva = struct.unpack_from("<I", data, optional + 120)[0]
    sections = [struct.unpack_from("<8sIIII", data, optional + optional_size + i * 40) for i in range(count)]

    def offset(rva):
        for _, vsize, vaddr, rsize, raw in sections:
            if vaddr <= rva < vaddr + max(vsize, rsize):
                return rva - vaddr + raw
        raise ValueError("RVA outside sections")

    names, entry = [], offset(import_rva)
    while name_rva := struct.unpack_from("<I", data, entry + 12)[0]:
        names.append(cstr(data, offset(name_rva)))
        entry += 20
    return names


def problems(path):
    data = path.read_bytes()
    if data[:4] == b"\x7fELF":
        needed, glibc = elf_info(data)
        found = []
        if glibc > MAX_GLIBC:
            found.append("needs GLIBC %d.%d, limit is %d.%d" % (*glibc, *MAX_GLIBC))
        if "libOpenCL.so.1" in needed and not (path.parent / "libOpenCL.so.1").is_file():
            found.append("needs libOpenCL.so.1, which is not bundled next to it")
        return found
    if data[:2] == b"MZ":
        # Delay-loaded libraries are in a separate table and do not show up here.
        found = [f"needs {name} (Visual C++ Redistributable)" for name in pe_imports(data) if VC_RUNTIME.match(name)]
        if any(name.lower() == "opencl.dll" for name in pe_imports(data)):
            found.append("needs OpenCL.dll (graphics driver) just to start")
        return found
    if data[:4] == b"\xcf\xfa\xed\xfe" and shutil.which("otool"):
        listing = subprocess.run(["otool", "-L", str(path)], capture_output=True, text=True, check=True).stdout
        libs = [line.split()[0] for line in listing.splitlines()[1:] if line.strip()]
        return [f"links {lib}" for lib in libs if not lib.startswith(("/usr/lib/", "/System/"))]
    return ["unknown binary format"]


def collect(args):
    for arg in map(Path, args):
        if arg.is_dir():
            yield from (arg / f"{n}{e}" for n in BINARIES for e in ("", ".exe") if (arg / f"{n}{e}").is_file())
        else:
            yield arg


def main(args):
    files = list(collect(args))
    if not files:
        print("no binaries found", file=sys.stderr)
        return 2
    failed = False
    for path in files:
        found = problems(path)
        failed |= bool(found)
        print(f"{'FAIL' if found else 'ok  '} {path.name}" + "".join(f"\n       {p}" for p in found))
    return int(failed)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
